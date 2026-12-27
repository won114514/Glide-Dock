//! Background official announcement fetcher, local cache, and popup selector.

mod storage;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dock_core::settings_ipc::{AnnouncementViewItem, SettingsAnnouncementsView};
use dock_core::{
    Announcement, AnnouncementAppAction, AnnouncementContext, AnnouncementSurface,
    DistributionChannel, LockRecover, ReleaseRouteMode, filter_and_sort_announcements,
    is_allowed_announcement_url, markdown_to_plain_text, parse_rfc3339_utc,
    select_popup_announcement,
};
use dock_platform_windows::fetch_remote_announcements;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app::WM_APP_ANNOUNCEMENTS;

use storage::{
    AnnouncementState, detect_distribution_channel, format_last_checked, format_utc_date,
    load_state, prune_expired_snoozes, push_bounded_id, save_state, state_path, unix_now,
};

const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(4);
const CHECK_INTERVAL_SECS: u64 = 6 * 60 * 60;
const UI_AUTO_CHECK_COOLDOWN_SECS: u64 = 60;
const MAX_SNOOZE_HOURS: u32 = 24 * 30;

enum WorkerCommand {
    CheckManual,
    CheckSilent,
    ReloadSchedule,
}

/// Verified action produced by [`AnnouncementService::resolve_action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResolvedAnnouncementAction {
    AppAction(AnnouncementAppAction),
    OpenUrl(String),
}

struct SharedAnnouncements {
    state: AnnouncementState,
    checking: bool,
    popped_this_session: BTreeSet<String>,
    persist: bool,
    state_file: PathBuf,
    channel: DistributionChannel,
}

/// UI-safe handle to the background announcement worker and local state cache.
#[derive(Clone)]
pub(super) struct AnnouncementService {
    shared: Arc<Mutex<SharedAnnouncements>>,
    commands: Sender<WorkerCommand>,
}

impl AnnouncementService {
    pub(super) fn new(persist: bool, owner: isize, route_mode: ReleaseRouteMode) -> Self {
        let state_file = state_path()
            .unwrap_or_else(|| std::env::temp_dir().join("Glide-Dock-announcements-state.json"));
        let mut initial = if persist {
            load_state(&state_file)
        } else {
            AnnouncementState::with_route(route_mode)
        };
        initial.route_mode = route_mode;
        if persist && prune_expired_snoozes(&mut initial.snoozed_until, unix_now()) {
            save_state(&state_file, &initial);
        }
        let channel = detect_distribution_channel();
        let shared = Arc::new(Mutex::new(SharedAnnouncements {
            state: initial,
            checking: false,
            popped_this_session: BTreeSet::new(),
            persist,
            state_file,
            channel,
        }));
        let (commands, receiver) = mpsc::channel();
        if persist {
            let worker_shared = Arc::clone(&shared);
            if let Err(error) = thread::Builder::new()
                .name("glide-announcement-worker".into())
                .spawn(move || announcement_worker(receiver, worker_shared, owner))
            {
                tracing::warn!(%error, "could not start the announcement worker");
            }
        }
        Self { shared, commands }
    }

    pub(super) fn view(&self) -> SettingsAnnouncementsView {
        let now = unix_now();
        let guard = self.shared.lock_recover();
        build_view(&guard, now)
    }

    pub(super) fn check_now(&self) {
        let can_check = {
            let guard = self.shared.lock_recover();
            guard.persist && !guard.checking
        };
        if can_check {
            let _ = self.commands.send(WorkerCommand::CheckManual);
        }
    }

    pub(super) fn check_if_needed(&self) {
        let should_trigger = {
            let guard = self.shared.lock_recover();
            if !guard.persist || !guard.state.enabled || guard.checking {
                false
            } else {
                let now = unix_now();
                guard.state.last_checked == 0
                    || !guard.state.error.is_empty()
                    || now < guard.state.last_checked
                    || now - guard.state.last_checked >= UI_AUTO_CHECK_COOLDOWN_SECS
            }
        };
        if should_trigger {
            let _ = self.commands.send(WorkerCommand::CheckSilent);
        }
    }

    pub(super) fn set_route_mode(&self, route_mode: ReleaseRouteMode) {
        let mut guard = self.shared.lock_recover();
        if guard.state.route_mode != route_mode {
            guard.state.route_mode = route_mode;
            persist_if_enabled(&guard);
        }
    }

    pub(super) fn set_config(&self, enabled: bool, popup_enabled: bool) {
        {
            let mut guard = self.shared.lock_recover();
            guard.state.enabled = enabled;
            guard.state.popup_enabled = popup_enabled;
            if !enabled {
                guard.state.error.clear();
            }
            persist_if_enabled(&guard);
        }
        let _ = self.commands.send(WorkerCommand::ReloadSchedule);
    }

    pub(super) fn mark_read(&self, id: &str) {
        let mut guard = self.shared.lock_recover();
        if push_bounded_id(&mut guard.state.read_ids, id) {
            persist_if_enabled(&guard);
        }
    }

    pub(super) fn mark_all_read(&self) {
        let now = unix_now();
        let mut guard = self.shared.lock_recover();
        let active = active_items(&guard, now);
        let mut dirty = false;
        for item in &active {
            dirty |= push_bounded_id(&mut guard.state.read_ids, &item.id);
        }
        if dirty {
            persist_if_enabled(&guard);
        }
    }

    pub(super) fn dismiss(&self, id: &str) {
        let mut guard = self.shared.lock_recover();
        let mut dirty = push_bounded_id(&mut guard.state.dismissed_ids, id);
        dirty |= push_bounded_id(&mut guard.state.read_ids, id);
        guard.state.snoozed_until.remove(id);
        guard.popped_this_session.insert(id.to_string());
        if dirty {
            persist_if_enabled(&guard);
        }
    }

    pub(super) fn snooze(&self, id: &str, hours: u32) {
        if id.is_empty() {
            return;
        }
        let clamped_hours = hours.clamp(1, MAX_SNOOZE_HOURS);
        let until = unix_now().saturating_add(u64::from(clamped_hours) * 3600);
        let mut guard = self.shared.lock_recover();
        guard.state.snoozed_until.insert(id.to_string(), until);
        guard.popped_this_session.insert(id.to_string());
        persist_if_enabled(&guard);
    }

    pub(super) fn take_pending_popup(&self) -> Option<AnnouncementViewItem> {
        let now = unix_now();
        let mut guard = self.shared.lock_recover();
        if !guard.state.enabled || !guard.state.popup_enabled {
            return None;
        }
        if prune_expired_snoozes(&mut guard.state.snoozed_until, now) {
            persist_if_enabled(&guard);
        }
        let active = active_items(&guard, now);
        let candidate = select_popup_announcement(
            &active,
            &guard.state.dismissed_ids,
            &guard.state.snoozed_until,
            now,
        )?;
        if guard.popped_this_session.contains(&candidate.id) {
            return None;
        }
        let id = candidate.id.clone();
        let item = to_view_item(candidate, &guard.state);
        guard.popped_this_session.insert(id);
        Some(item)
    }

    pub(super) fn resolve_action(&self, id: &str) -> Option<ResolvedAnnouncementAction> {
        let now = unix_now();
        let guard = self.shared.lock_recover();
        let active = active_items(&guard, now);
        let entry = active.into_iter().find(|item| item.id == id)?;
        resolve_item_action(&entry, cfg!(feature = "store"))
    }
}

fn resolve_item_action(
    entry: &Announcement,
    store_build: bool,
) -> Option<ResolvedAnnouncementAction> {
    let action = entry.action.as_ref()?;
    if let Some(app_action) = action.app_action {
        return Some(ResolvedAnnouncementAction::AppAction(app_action));
    }
    if let Some(url) = action.url.as_deref()
        && is_allowed_announcement_url(url, store_build)
    {
        return Some(ResolvedAnnouncementAction::OpenUrl(url.to_string()));
    }
    None
}

fn persist_if_enabled(guard: &SharedAnnouncements) {
    if guard.persist {
        save_state(&guard.state_file, &guard.state);
    }
}

fn active_items(guard: &SharedAnnouncements, now_unix: u64) -> Vec<Announcement> {
    let Some(feed) = guard.state.cached_feed.as_ref() else {
        return Vec::new();
    };
    let ctx = AnnouncementContext {
        now_unix,
        app_version: env!("CARGO_PKG_VERSION"),
        surface: AnnouncementSurface::Desktop,
        channel: guard.channel,
    };
    filter_and_sort_announcements(feed, &ctx)
}

fn to_view_item(item: &Announcement, state: &AnnouncementState) -> AnnouncementViewItem {
    let published_text = parse_rfc3339_utc(&item.published_at)
        .map(format_utc_date)
        .unwrap_or_else(|| item.published_at.clone());
    let expires_text = item
        .expires_at
        .as_deref()
        .and_then(parse_rfc3339_utc)
        .map(format_utc_date)
        .unwrap_or_default();
    let version_range_text = format_version_range(
        item.target.min_version.as_deref(),
        item.target.max_version.as_deref(),
    );
    let resolved = resolve_item_action(item, cfg!(feature = "store"));
    let (action_label, has_action) = match (item.action.as_ref(), resolved) {
        (Some(action), Some(_)) => (action.label.clone(), true),
        _ => (String::new(), false),
    };
    AnnouncementViewItem {
        id: item.id.clone(),
        title: item.title.clone(),
        summary: item.summary.clone(),
        body: markdown_to_plain_text(&item.body),
        level: item.level.as_id().to_string(),
        level_label: item.level.label().to_string(),
        category_label: item.category.label().to_string(),
        pinned: item.pinned,
        published_text,
        expires_text,
        version_range_text,
        unread: !state.read_ids.iter().any(|id| id == &item.id),
        dismissed: state.dismissed_ids.iter().any(|id| id == &item.id),
        action_label,
        has_action,
    }
}

fn format_version_range(min_ver: Option<&str>, max_ver: Option<&str>) -> String {
    match (min_ver, max_ver) {
        (Some(lo), Some(hi)) => format!(
            "v{} – v{}",
            lo.trim_start_matches('v'),
            hi.trim_start_matches('v')
        ),
        (Some(lo), None) => format!("≥ v{}", lo.trim_start_matches('v')),
        (None, Some(hi)) => format!("≤ v{}", hi.trim_start_matches('v')),
        (None, None) => String::new(),
    }
}

fn build_view(guard: &SharedAnnouncements, now_unix: u64) -> SettingsAnnouncementsView {
    let active = active_items(guard, now_unix);
    let items: Vec<AnnouncementViewItem> = active
        .iter()
        .map(|entry| to_view_item(entry, &guard.state))
        .collect();
    let unread_count = items.iter().filter(|item| item.unread).count() as u32;
    let status = if !guard.state.enabled {
        "已关闭自动接收公告（可点击刷新手动获取）。".to_string()
    } else if guard.checking {
        "正在同步官方公告…".to_string()
    } else if !guard.state.error.is_empty() {
        "公告同步失败，已保留本地缓存。".to_string()
    } else if items.is_empty() {
        "当前没有生效中的官方公告。".to_string()
    } else {
        format!("当前共 {} 条生效公告。", items.len())
    };
    SettingsAnnouncementsView {
        checking: guard.checking,
        enabled: guard.state.enabled,
        popup_enabled: guard.state.popup_enabled,
        status,
        source: guard.state.source.clone(),
        last_check_text: format_last_checked(guard.state.last_checked, now_unix),
        unread_count,
        error: guard.state.error.clone(),
        items,
    }
}

fn announcement_worker(
    receiver: Receiver<WorkerCommand>,
    shared: Arc<Mutex<SharedAnnouncements>>,
    owner: isize,
) {
    // Yield briefly after startup so cold-start rendering stays contention-free.
    match receiver.recv_timeout(STARTUP_CHECK_DELAY) {
        Ok(WorkerCommand::CheckManual) => fetch_and_store(&shared, owner),
        Ok(WorkerCommand::CheckSilent) => {
            if shared.lock_recover().state.enabled {
                fetch_and_store(&shared, owner);
            }
        }
        Ok(WorkerCommand::ReloadSchedule) => {}
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let should_check = {
                let guard = shared.lock_recover();
                guard.state.enabled && should_check_periodic(guard.state.last_checked, unix_now())
            };
            if should_check {
                fetch_and_store(&shared, owner);
            }
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => return,
    }

    loop {
        match receiver.recv_timeout(Duration::from_secs(CHECK_INTERVAL_SECS)) {
            Ok(WorkerCommand::CheckManual) => fetch_and_store(&shared, owner),
            Ok(WorkerCommand::CheckSilent) => {
                if shared.lock_recover().state.enabled {
                    fetch_and_store(&shared, owner);
                }
            }
            Ok(WorkerCommand::ReloadSchedule) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let should_check = {
                    let guard = shared.lock_recover();
                    guard.state.enabled
                        && should_check_periodic(guard.state.last_checked, unix_now())
                };
                if should_check {
                    fetch_and_store(&shared, owner);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn should_check_periodic(last_checked: u64, now: u64) -> bool {
    last_checked == 0 || now < last_checked || now - last_checked >= CHECK_INTERVAL_SECS
}

fn fetch_and_store(shared: &Arc<Mutex<SharedAnnouncements>>, owner: isize) {
    let route_mode = {
        let mut guard = shared.lock_recover();
        if guard.checking {
            return;
        }
        guard.checking = true;
        guard.state.error.clear();
        guard.state.route_mode
    };
    notify_owner(owner);

    let result = fetch_remote_announcements(route_mode);
    let now = unix_now();
    {
        let mut guard = shared.lock_recover();
        guard.checking = false;
        guard.state.last_checked = now;
        prune_expired_snoozes(&mut guard.state.snoozed_until, now);
        match result {
            Ok(remote) => {
                guard.state.cached_feed = Some(remote.feed);
                guard.state.source = format!(
                    "{}（{} ms）",
                    remote.source.label(),
                    remote.elapsed.as_millis().max(1)
                );
                guard.state.error.clear();
            }
            Err(error) => {
                tracing::debug!(%error, "announcement fetch failed; keeping cached feed");
                guard.state.error = error;
            }
        }
        persist_if_enabled(&guard);
    }
    notify_owner(owner);
}

fn notify_owner(owner: isize) {
    if owner == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(owner as *mut _)),
            WM_APP_ANNOUNCEMENTS,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::{
        AnnouncementAction, AnnouncementCategory, AnnouncementFeed, AnnouncementLevel,
        AnnouncementTarget,
    };

    fn sample_service_with_feed(feed: AnnouncementFeed) -> AnnouncementService {
        let (commands, _) = mpsc::channel();
        AnnouncementService {
            shared: Arc::new(Mutex::new(SharedAnnouncements {
                state: AnnouncementState {
                    cached_feed: Some(feed),
                    ..AnnouncementState::default()
                },
                checking: false,
                popped_this_session: BTreeSet::new(),
                persist: false,
                state_file: PathBuf::new(),
                channel: DistributionChannel::Installer,
            })),
            commands,
        }
    }

    #[test]
    fn tracks_read_dismiss_snooze_and_session_popup_dedup() {
        let feed = AnnouncementFeed {
            schema_version: 1,
            updated_at: "2026-12-27T08:00:00Z".into(),
            announcements: vec![Announcement {
                id: "pop-1".into(),
                title: "Notice".into(),
                summary: "Summary".into(),
                body: "Body".into(),
                level: AnnouncementLevel::Warning,
                category: AnnouncementCategory::Release,
                pinned: true,
                popup: true,
                published_at: "2026-12-27T00:00:00Z".into(),
                starts_at: None,
                expires_at: None,
                revoked: false,
                target: AnnouncementTarget::default(),
                action: Some(AnnouncementAction {
                    label: "Update".into(),
                    app_action: Some(AnnouncementAppAction::OpenUpdate),
                    web_path: Some("/download".into()),
                    url: Some("https://github.com/won114514/Glide-Dock/releases".into()),
                }),
            }],
        };

        let svc = sample_service_with_feed(feed);
        assert_eq!(svc.view().unread_count, 1);
        assert_eq!(
            svc.resolve_action("pop-1"),
            Some(ResolvedAnnouncementAction::AppAction(
                AnnouncementAppAction::OpenUpdate
            ))
        );
        assert!(svc.take_pending_popup().is_some());
        // Session deduplication suppresses repeat popups until next launch.
        assert!(svc.take_pending_popup().is_none());

        svc.mark_read("pop-1");
        assert_eq!(svc.view().unread_count, 0);
        svc.dismiss("pop-1");
        assert!(svc.view().items[0].dismissed);
    }

    #[test]
    fn blocks_exe_download_links_for_store_builds() {
        let entry = Announcement {
            id: "dl-1".into(),
            title: "Download".into(),
            summary: String::new(),
            body: String::new(),
            level: AnnouncementLevel::Info,
            category: AnnouncementCategory::Release,
            pinned: false,
            popup: false,
            published_at: "2026-12-27T00:00:00Z".into(),
            starts_at: None,
            expires_at: None,
            revoked: false,
            target: AnnouncementTarget::default(),
            action: Some(AnnouncementAction {
                label: "Setup".into(),
                app_action: None,
                web_path: None,
                url: Some("https://github.com/won114514/Glide-Dock/releases/download/v0.6.9/Glide-Dock-v0.6.9-Setup.exe".into()),
            }),
        };
        assert!(resolve_item_action(&entry, false).is_some());
        assert!(resolve_item_action(&entry, true).is_none());
    }
}
