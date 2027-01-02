//! Dock command dispatch, item mutations, launching, persistence, and font sync.

use std::sync::Arc;

use dock_core::DockState;
use dock_core::events::DockCommand;
use dock_core::models::{DockItem, ItemKind, LaunchType, is_recycle_bin_target};
use dock_core::state::MenuIcon;
use dock_platform_windows::{
    RecycleAction, RecycleBinState, RecycleJob, ResolvedEntry, RunningWindowAction,
    focus_or_toggle_running_app, is_remote_path, load_font_catalog, open_path, open_start_menu,
    release_mouse, reveal,
};
use dock_render::icons::IconMap;
use dock_storage::LoadOutcome;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{
    DockApp, RECYCLE_POLL_MS, RUNNING_DEBOUNCE_MS, SAVE_DEBOUNCE_MS, TIMER_RECYCLE_POLL,
    TIMER_RUNNING, TIMER_SAVE, collect_existence_checks, compute_empty_unresolved, palette_for,
    resolve_theme,
};

pub(super) fn insert_item_at(
    items: &mut Vec<DockItem>,
    item: DockItem,
    at: Option<usize>,
) -> usize {
    let index = at.unwrap_or(items.len()).min(items.len());
    items.insert(index, item);
    index
}

impl DockApp {
    /// Single entry point for user intents.
    pub fn dispatch(&mut self, command: DockCommand) {
        match command {
            DockCommand::AddPaths { paths, at } => self.add_paths(paths, at),
            DockCommand::RemoveItem { id } => self.remove_item(id),
            DockCommand::MoveItem { from, to } => self.move_item(from, to),
            DockCommand::Activate { id } => {
                tracing::debug!(id, "activate command");
                self.activate(id);
            }
            DockCommand::OpenItemLocation { id } => self.open_item_location(id),
            DockCommand::OpenMenu { target, at } => self.open_menu(target, at),
        }
    }

    fn add_paths(&mut self, paths: Vec<String>, at: Option<usize>) {
        if paths.is_empty() {
            return;
        }
        // `.lnk` resolution runs on a dedicated STA worker; the drop handler
        // must never block the message loop on COM or a slow network path.
        self.resolve_service
            .get_or_init(|| super::ResolveService::spawn(self.hwnd))
            .request(paths, at);
    }

    pub(super) fn schedule_unresolved_check(&mut self) {
        self.unresolved_gen = self.unresolved_gen.wrapping_add(1);
        self.state.unresolved = compute_empty_unresolved(&self.config);
        if !self.persist {
            return;
        }
        let checks = collect_existence_checks(&self.config);
        if checks.is_empty() {
            return;
        }
        let generation = self.unresolved_gen;
        self.resolve_service
            .get_or_init(|| super::ResolveService::spawn(self.hwnd))
            .request_existence_check(generation, checks);
    }

    pub(super) fn on_paths_resolved(&mut self) {
        let batches = self
            .resolve_service
            .get()
            .map(|worker| worker.drain())
            .unwrap_or_default();
        if batches.is_empty() {
            return;
        }
        for batch in batches {
            if let Some((generation, results)) = batch.existence_results
                && generation == self.unresolved_gen
            {
                let mut next = compute_empty_unresolved(&self.config);
                for (id, exists) in results {
                    if !exists {
                        next.insert(id);
                    }
                }
                if next != self.state.unresolved {
                    self.state.unresolved = next;
                    self.animate_background();
                }
            }
            self.apply_replacements(batch.replacements);
            self.add_resolved(batch.at, batch.entries);
        }
    }

    /// Upgrades migrated `.lnk` entries in place, keeping their id and slot.
    fn apply_replacements(&mut self, replacements: Vec<(u32, ResolvedEntry)>) {
        let mut upgraded = 0;
        for (id, resolved) in replacements {
            let Some(item) = self.config.items.iter_mut().find(|item| item.id == id) else {
                continue;
            };
            let mut replacement = resolved.into_item(id);
            // A hand-set label or custom icon outranks whatever the resolver derived.
            if !item.display_name.trim().is_empty() {
                replacement.display_name = item.display_name.clone();
            }
            replacement.custom_icon = item.custom_icon.clone();
            *item = replacement;
            self.icons.remove(id);
            if let Some(service) = self.icon_service.get() {
                service.cancel(id);
            }
            upgraded += 1;
        }
        if upgraded == 0 {
            return;
        }
        self.presenter.prune_dead_textures();
        // The upgraded target may itself be absent on this machine.
        self.schedule_unresolved_check();
        self.rebuild_running_targets();
        self.request_viewport_icons();
        self.sync_settings_icons_if_open();
        self.mark_dirty();
        self.animate();
        tracing::info!(count = upgraded, "shortcut entries re-resolved");
    }

    /// Re-resolves `.lnk` targets left behind by the v4 → v5 migration so an
    /// exported config stops depending on shortcut files unique to this machine.
    pub(super) fn upgrade_legacy_shortcuts(&mut self) {
        const MAX_UPGRADES: usize = 32;
        let jobs: Vec<(u32, String)> = self
            .config
            .items
            .iter()
            .filter(|item| {
                let trimmed = item.target_path.trim();
                item.launch_type == LaunchType::Shortcut
                    && !is_remote_path(trimmed)
                    && trimmed.to_ascii_lowercase().ends_with(".lnk")
            })
            .take(MAX_UPGRADES)
            .map(|item| (item.id, item.target_path.trim().to_string()))
            .collect();
        if jobs.is_empty() {
            return;
        }
        tracing::info!(count = jobs.len(), "re-resolving migrated shortcuts");
        self.resolve_service
            .get_or_init(|| super::ResolveService::spawn(self.hwnd))
            .request_replace(jobs);
    }

    pub(super) fn cancel_picker_scans(&mut self) {
        if std::mem::take(&mut self.store_scan_pending)
            && let Some(worker) = self.store_apps.get()
        {
            worker.cancel();
        }
        if std::mem::take(&mut self.system_scan_pending)
            && let Some(worker) = self.system_items.get()
        {
            worker.cancel();
        }
        self.pending_store_insert_at = None;
        self.pending_system_insert_at = None;
    }

    pub(super) fn begin_store_scan(&mut self, at: Option<usize>) {
        self.cancel_picker_scans();
        self.store_scan_pending = self
            .store_apps
            .get_or_init(|| super::StoreAppService::spawn(self.hwnd))
            .request();
        if self.store_scan_pending {
            self.pending_store_insert_at = at;
        } else {
            self.store_apps.take();
            self.close_menu();
            self.set_error("无法扫描商店应用，请重试".to_string());
        }
    }

    pub(super) fn on_store_apps(&mut self) {
        let Some(apps) = self
            .store_apps
            .get()
            .map(|worker| worker.drain())
            .unwrap_or_default()
            .into_iter()
            .last()
        else {
            return;
        };
        // Wakeups may outlive their originating request. A stale wake must
        // not consume a newer menu's insertion point or pending flag.
        self.store_scan_pending = false;
        let insert_at = self.pending_store_insert_at.take();
        if !self.accept_picker_result(MenuIcon::StoreApp) {
            return;
        }
        let entries = apps
            .into_iter()
            .map(|entry| ResolvedEntry::packaged_app(entry.display_name, entry.aumid))
            .collect();
        self.open_item_picker(entries, insert_at, MenuIcon::StoreApp);
    }

    pub(super) fn begin_system_scan(&mut self, at: Option<usize>) {
        self.cancel_picker_scans();
        self.system_scan_pending = self
            .system_items
            .get_or_init(|| super::SystemItemService::spawn(self.hwnd))
            .request();
        if self.system_scan_pending {
            self.pending_system_insert_at = at;
        } else {
            self.system_items.take();
            self.close_menu();
            self.set_error("无法扫描系统项，请重试".to_string());
        }
    }

    pub(super) fn on_system_items(&mut self) {
        let Some(items) = self
            .system_items
            .get()
            .map(|worker| worker.drain())
            .unwrap_or_default()
            .into_iter()
            .last()
        else {
            return;
        };
        // Wakeups may outlive their originating request. A stale wake must
        // not consume a newer menu's insertion point or pending flag.
        self.system_scan_pending = false;
        let insert_at = self.pending_system_insert_at.take();
        if !self.accept_picker_result(MenuIcon::Folder) {
            return;
        }
        let entries = items
            .into_iter()
            .map(|entry| ResolvedEntry::system_item(entry.display_name, entry.parsing_name))
            .collect();
        self.open_item_picker(entries, insert_at, MenuIcon::Folder);
    }

    /// Sends dropped paths to the Recycle Bin instead of pinning them.
    pub(super) fn recycle_dropped_paths(&mut self, paths: Vec<String>) {
        self.recycle
            .get_or_init(|| super::RecycleService::spawn(self.hwnd))
            .request(RecycleJob::Delete(paths));
    }

    /// Empties the bin; the shell shows its own confirmation on the worker.
    pub(super) fn empty_recycle_bin(&mut self) {
        self.recycle
            .get_or_init(|| super::RecycleService::spawn(self.hwnd))
            .request(RecycleJob::Empty);
    }

    pub(super) fn on_recycle_result(&mut self) {
        for report in self
            .recycle
            .get()
            .map(|worker| worker.drain())
            .unwrap_or_default()
        {
            if let Some(error) = report.error.as_ref() {
                self.set_error(error.clone());
            }
            let force = matches!(
                report.action,
                RecycleAction::Deleted | RecycleAction::Emptied
            ) && report.error.is_none();
            self.apply_recycle_state(report.state, force);
        }
    }

    /// Id of the pinned Recycle Bin entry, when present.
    pub(super) fn recycle_bin_item_id(&self) -> Option<u32> {
        self.config
            .items
            .iter()
            .find(|item| is_recycle_bin_target(&item.target_path))
            .map(|item| item.id)
    }

    /// Periodic poll so deletes/empties performed outside the Dock still refresh
    /// the pinned bin icon and tooltip.
    pub(super) fn poll_recycle_bin(&mut self) {
        if self.dock_hidden
            || !self.window_visible
            || (self.fullscreen_active && self.config.behavior.yield_to_fullscreen)
        {
            return;
        }
        if self.recycle_bin_item_id().is_some() {
            self.recycle
                .get_or_init(|| super::RecycleService::spawn(self.hwnd))
                .request(RecycleJob::Query);
        }
    }

    fn apply_recycle_state(&mut self, state: Option<RecycleBinState>, force: bool) {
        let Some(state) = state else {
            return;
        };
        let prev_empty = self.state.recycle_bin_count.map(|count| count == 0);
        let next_empty = Some(state.item_count == 0);
        let changed = self.state.recycle_bin_count != Some(state.item_count);
        self.state.recycle_bin_count = Some(state.item_count);
        if let Some(id) = self.recycle_bin_item_id() {
            if prev_empty != next_empty || force {
                self.refresh_icon(id);
                self.animate_background();
            } else if changed {
                self.animate_background();
            }
        }
    }

    /// Keeps the recycle poll timer alive only while a bin entry is pinned.
    pub(super) fn sync_recycle_poll_timer(&mut self) {
        let wanted = self.persist && self.recycle_bin_item_id().is_some();
        if wanted == self.recycle_poll_timer {
            return;
        }
        if wanted {
            let created =
                unsafe { SetTimer(Some(self.hwnd), TIMER_RECYCLE_POLL, RECYCLE_POLL_MS, None) };
            self.recycle_poll_timer = created != 0;
            self.poll_recycle_bin();
        } else {
            self.kill_timer(TIMER_RECYCLE_POLL);
            self.recycle_poll_timer = false;
            self.state.recycle_bin_count = None;
        }
    }

    pub(super) fn add_start_widget(&mut self, at: Option<usize>) {
        if self
            .config
            .items
            .iter()
            .any(|item| item.kind == ItemKind::Widget && item.target_path == "start_menu")
        {
            self.set_error("开始菜单已经在 Dock 中".to_string());
            return;
        }
        let mut item = DockItem::widget(0, "开始菜单", "start_menu");
        item.id = self.config.allocate_id();
        self.insert_builtin(item, at);
    }

    pub(super) fn add_separator(&mut self, at: Option<usize>) {
        let mut item = DockItem::separator(0);
        item.id = self.config.allocate_id();
        self.insert_builtin(item, at);
    }

    fn insert_builtin(&mut self, item: DockItem, at: Option<usize>) {
        let id = item.id;
        let index = insert_item_at(&mut self.config.items, item, at);
        self.state.hovered = None;
        self.state.pressed = None;
        self.state.tooltip.index = None;
        self.state.unresolved.remove(&id);
        self.relayout_window(self.window_visible);
        self.sync_settings_icons_if_open();
        self.mark_dirty();
        self.apply_dock_layer();
        self.animate();
        tracing::info!(%id, index, "built-in dock item added");
    }

    pub(super) fn add_picker_entry(&mut self, at: Option<usize>, entry: ResolvedEntry) {
        if self.config.items.iter().any(|existing| {
            existing
                .target_path
                .eq_ignore_ascii_case(&entry.target_path)
        }) {
            self.set_error(format!("「{}」已经在 Dock 中", entry.display_name));
            return;
        }
        self.add_resolved(at, vec![entry]);
    }

    fn add_resolved(&mut self, at: Option<usize>, entries: Vec<ResolvedEntry>) {
        if entries.is_empty() {
            return;
        }
        let start = at
            .unwrap_or(self.config.items.len())
            .min(self.config.items.len());
        let mut seen_keys: std::collections::HashSet<String> = self
            .config
            .items
            .iter()
            .filter_map(DockItem::dedup_key)
            .collect();
        let mut used_ids: Option<std::collections::HashSet<u32>> =
            (entries.len() > 1).then(|| self.config.items.iter().map(|item| item.id).collect());
        let mut new_items: Vec<DockItem> = Vec::with_capacity(entries.len());
        for resolved in entries {
            if resolved.target_path.trim().is_empty() {
                continue;
            }
            let mut item = resolved.into_item(0);
            if let Some(key) = item.dedup_key()
                && !seen_keys.insert(key)
            {
                continue;
            }
            let id = if let Some(ids) = used_ids.as_mut() {
                let mut candidate = self.config.next_item_id.max(1);
                while ids.contains(&candidate) {
                    match candidate.checked_add(1) {
                        Some(next) => candidate = next,
                        None => break,
                    }
                }
                ids.insert(candidate);
                self.config.next_item_id = candidate.saturating_add(1);
                candidate
            } else {
                self.config.allocate_id()
            };
            item.id = id;
            new_items.push(item);
        }
        let added = new_items.len();
        if added == 0 {
            return;
        }
        self.config.items.splice(start..start, new_items);
        self.schedule_unresolved_check();
        self.rebuild_running_targets();
        self.state.hovered = None;
        self.state.tooltip.index = None;
        self.relayout_window(self.window_visible);
        self.sync_settings_icons_if_open();
        self.mark_dirty();
        self.animate();
        tracing::info!(count = added, "items added");
    }

    fn remove_item(&mut self, id: u32) {
        let Some(index) = self.config.items.iter().position(|item| item.id == id) else {
            return;
        };
        self.cancel_drag(true);
        let removed_custom = self.config.items.remove(index).custom_icon;
        if let Some(old) = removed_custom {
            let still_used = self
                .config
                .items
                .iter()
                .any(|item| item.custom_icon.as_deref() == Some(old.as_str()));
            dock_platform_windows::remove_unreferenced_custom_icon(
                &dock_storage::custom_icons_dir(),
                &old,
                still_used,
            );
        }
        self.icons.remove(id);
        if let Some(service) = self.icon_service.get() {
            service.cancel(id);
        }
        self.presenter.prune_dead_textures();
        self.state.running.remove(&id);
        self.rebuild_running_targets();
        self.state.unresolved.remove(&id);
        self.state.hovered = None;
        self.state.pressed = None;
        self.state.drag = None;
        self.state.tooltip.index = None;
        self.motion.set_pointer(self.now(), self.state.cursor, None);
        self.tooltip_spring.set_target(0.0);
        release_mouse();
        self.relayout_window(self.window_visible);
        self.sync_settings_icons_if_open();
        self.mark_dirty();
        self.animate();
        tracing::info!(id, "item removed");
    }

    fn move_item(&mut self, from: usize, to: usize) {
        self.move_item_with_motion(from, to, None);
    }

    pub(super) fn move_item_with_motion(
        &mut self,
        from: usize,
        to: usize,
        dropped_center_x: Option<f32>,
    ) {
        let length = self.config.items.len();
        if from >= length || length == 0 {
            return;
        }
        let hovered_id = self
            .state
            .hovered
            .and_then(|index| self.config.items.get(index).map(|item| item.id));
        let to = to.min(length - 1);
        if from == to {
            return;
        }
        let old_positions: Vec<_> = self
            .visible_items()
            .iter()
            .map(|item| item.id)
            .zip(self.geometry.slot_centers_slice().iter().copied())
            .collect();
        let moved_id = self.config.items[from].id;
        let item = self.config.items.remove(from);
        self.config.items.insert(to, item);

        self.state.hovered =
            hovered_id.and_then(|id| self.config.items.iter().position(|item| item.id == id));
        self.relayout_window(self.window_visible);
        let visible_start = self.viewport_offset.min(self.config.items.len());
        let visible_end = visible_start
            .saturating_add(self.visible_item_count)
            .min(self.config.items.len());
        self.motion.commit_drag_positions(
            old_positions,
            &self.config.items[visible_start..visible_end],
            &self.geometry,
            moved_id,
            dropped_center_x,
        );
        let local_hovered = self.state.hovered.and_then(|i| self.to_visible_slot(i));
        self.motion
            .set_pointer(self.now(), self.state.cursor, local_hovered);
        self.sync_settings_icons_if_open();
        self.mark_dirty();
        self.animate();
    }

    pub(super) fn begin_pick_custom_icon(&mut self, id: u32) {
        if self.read_only {
            self.set_error("配置为只读，无法修改图标".to_string());
            return;
        }
        if !self
            .config
            .items
            .iter()
            .any(|item| item.id == id && item.kind != ItemKind::Separator)
        {
            return;
        }
        if !self.icon_picker_service().pick_for_item(id) {
            self.set_error("已有图标选择对话框正在打开".to_string());
        }
    }

    pub(crate) fn on_icon_picked(&mut self) {
        let Some(service) = self.icon_picker_service.get() else {
            return;
        };
        for (item_id, result) in service.drain() {
            match result {
                Ok(Some(icon_ref)) => {
                    self.set_item_custom_icon_ref(item_id, icon_ref);
                }
                Ok(None) => {}
                Err(error) => {
                    self.set_error(error);
                }
            }
        }
    }

    pub(super) fn set_item_custom_icon_ref(&mut self, id: u32, icon_ref: String) -> bool {
        self.set_item_custom_icon_ref_inner(id, icon_ref, true)
    }

    pub(super) fn set_item_custom_icon_ref_inner(
        &mut self,
        id: u32,
        icon_ref: String,
        sync_ui: bool,
    ) -> bool {
        if self.read_only {
            self.set_error("配置为只读，无法修改图标".to_string());
            return false;
        }
        let Some(normalized) =
            dock_core::CustomIconRef::parse(&icon_ref).map(|r| r.to_storage_string())
        else {
            self.set_error("无效的自定义图标引用".to_string());
            return false;
        };
        let old_ref = {
            let Some(item) = self
                .config
                .items
                .iter_mut()
                .find(|item| item.id == id && item.kind != ItemKind::Separator)
            else {
                return false;
            };
            item.custom_icon.replace(normalized)
        };
        if let Some(old) = old_ref {
            let still_used = self
                .config
                .items
                .iter()
                .any(|item| item.custom_icon.as_deref() == Some(old.as_str()));
            dock_platform_windows::remove_unreferenced_custom_icon(
                &dock_storage::custom_icons_dir(),
                &old,
                still_used,
            );
        }
        self.reload_item_icon(id);
        if sync_ui {
            self.sync_settings_icons_if_open();
        }
        self.mark_dirty();
        true
    }

    pub(super) fn reset_item_icon(&mut self, id: u32) -> bool {
        self.reset_item_icon_inner(id, true)
    }

    pub(super) fn reset_item_icon_inner(&mut self, id: u32, sync_ui: bool) -> bool {
        if self.read_only {
            self.set_error("配置为只读，无法修改图标".to_string());
            return false;
        }
        let old_ref = {
            let Some(item) = self.config.items.iter_mut().find(|item| item.id == id) else {
                return false;
            };
            item.custom_icon.take()
        };
        let Some(old) = old_ref else {
            return false;
        };
        let still_used = self
            .config
            .items
            .iter()
            .any(|item| item.custom_icon.as_deref() == Some(old.as_str()));
        dock_platform_windows::remove_unreferenced_custom_icon(
            &dock_storage::custom_icons_dir(),
            &old,
            still_used,
        );
        self.reload_item_icon(id);
        if sync_ui {
            self.sync_settings_icons_if_open();
        }
        self.mark_dirty();
        true
    }

    pub(super) fn reset_all_custom_icons_inner(&mut self, sync_ui: bool) -> usize {
        if self.read_only {
            self.set_error("配置为只读，无法修改图标".to_string());
            return 0;
        }
        let mut removed = Vec::new();
        for item in &mut self.config.items {
            if let Some(old) = item.custom_icon.take() {
                removed.push(old);
            }
        }
        if removed.is_empty() {
            return 0;
        }
        let custom_dir = dock_storage::custom_icons_dir();
        for old in &removed {
            dock_platform_windows::remove_unreferenced_custom_icon(&custom_dir, old, false);
        }
        self.reload_all_icons();
        if sync_ui {
            self.sync_settings_icons_if_open();
        }
        self.mark_dirty();
        removed.len()
    }

    fn activate(&mut self, id: u32) {
        let Some(item) = self.config.items.iter().find(|item| item.id == id) else {
            return;
        };
        if item.kind == ItemKind::Separator {
            return;
        }
        if item.kind == ItemKind::Widget {
            let result = match item.target_path.as_str() {
                "start_menu" => open_start_menu(),
                _ => Err("未知的小组件".to_string()),
            };
            if let Err(error) = result {
                self.set_error(format!("无法执行「{}」：{error}", item.label()));
            }
            return;
        }
        let mut known_confirmed = None;
        if item.kind == ItemKind::Application && self.config.behavior.focus_running_window {
            let toggle_foreground = self.click_prev_foreground.take().or(self.prev_foreground);
            match focus_or_toggle_running_app(
                item.target_path.trim(),
                toggle_foreground,
                &self.own_hwnds(),
            ) {
                RunningWindowAction::Focused | RunningWindowAction::Minimized => {
                    self.animate();
                    return;
                }
                RunningWindowAction::NotFound => {
                    known_confirmed = Some(false);
                }
            }
        }
        self.launch_new_window_with_confirmed(id, known_confirmed);
    }

    pub(super) fn launch_new_window(&mut self, id: u32) {
        self.launch_new_window_with_confirmed(id, None);
    }

    fn launch_new_window_with_confirmed(&mut self, id: u32, known_confirmed: Option<bool>) {
        let Some(item) = self.config.items.iter().find(|item| item.id == id) else {
            return;
        };
        if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
            return;
        }
        let confirmed = known_confirmed.unwrap_or_else(|| {
            item.kind != ItemKind::Application || self.state.running.contains(&id)
        });
        self.motion.begin_launch(self.now(), id, confirmed);
        self.launcher
            .get_or_init(|| crate::launcher::LauncherService::new(self.hwnd))
            .request(item);
        if !confirmed && known_confirmed.is_none() {
            self.refresh_running();
        }
        self.animate();
    }

    pub(super) fn run_as_admin(&mut self, id: u32) {
        let Some(item) = self.config.items.iter().find(|item| item.id == id) else {
            return;
        };
        if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
            return;
        }
        let confirmed = item.kind != ItemKind::Application || self.state.running.contains(&id);
        self.motion.begin_launch(self.now(), id, confirmed);
        self.launcher
            .get_or_init(|| crate::launcher::LauncherService::new(self.hwnd))
            .request_admin(item);
        if !confirmed {
            self.refresh_running();
        }
        self.animate();
    }

    pub(super) fn on_launch_results(&mut self) {
        let results = self
            .launcher
            .get()
            .map(|worker| worker.drain())
            .unwrap_or_default();
        for (id, result) in results {
            match result {
                Ok(()) => {
                    tracing::info!(id, "launcher accepted request");
                }
                Err(error) => {
                    self.motion.launch_failed(self.now(), id, &self.metrics);
                    // A failed relaunch must not clear a dot for an app that is
                    // still running.
                    self.refresh_running();
                    let label = self
                        .config
                        .items
                        .iter()
                        .find(|item| item.id == id)
                        .map_or_else(|| "应用".to_string(), |item| item.label().to_string());
                    tracing::error!(id, %error, "launch failed");
                    self.set_error(format!("无法启动「{label}」：{error}"));
                    self.animate();
                }
            }
        }
    }

    pub(super) fn on_window_event(&mut self) {
        if self.running_timer {
            return;
        }
        let timer = unsafe { SetTimer(Some(self.hwnd), TIMER_RUNNING, RUNNING_DEBOUNCE_MS, None) };
        if timer == 0 {
            // If the debounce timer is unavailable, enqueue the scan now.
            self.refresh_running();
            self.flush_display_events();
        } else {
            self.running_timer = true;
        }
    }

    fn open_item_location(&mut self, id: u32) {
        let Some(item) = self.config.items.iter().find(|item| item.id == id) else {
            return;
        };
        if let Err(error) = reveal(item) {
            self.set_error(format!("无法打开文件位置：{error}"));
        }
    }

    pub(super) fn mark_dirty(&mut self) {
        self.sync_recycle_poll_timer();
        if !self.persist {
            return;
        }
        if self.read_only {
            if !self.read_only_warned {
                self.read_only_warned = true;
                tracing::warn!("configuration is read-only; changes will not be saved");
            }
            return;
        }
        let created = unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SAVE);
            SetTimer(Some(self.hwnd), TIMER_SAVE, SAVE_DEBOUNCE_MS, None)
        };
        self.save_timer = created != 0;
        if created == 0 {
            // Timer resources exhausted: persist now rather than losing the edit
            // behind a debounce timer that will never fire.
            tracing::warn!("save timer unavailable; saving immediately");
            self.save_now();
        }
    }

    pub(super) fn save_async(&mut self) {
        self.kill_timer(TIMER_SAVE);
        self.save_timer = false;
        if !self.persist || self.read_only {
            return;
        }
        self.config_writer.enqueue(&self.config);
    }

    pub(super) fn save_now(&mut self) {
        self.kill_timer(TIMER_SAVE);
        self.save_timer = false;
        if !self.persist || self.read_only {
            return;
        }
        self.config_writer.discard_pending_and_wait();
        if let Err(error) = self.store.save(&self.config) {
            tracing::error!(%error, "failed to save configuration");
        }
    }

    pub(super) fn reload_config(&mut self) -> bool {
        match self.store.load() {
            Ok(outcome) => {
                self.apply_loaded_outcome(outcome);
                true
            }
            Err(error) => {
                self.set_error(format!("重新加载配置失败：{error}"));
                false
            }
        }
    }

    /// Rebuilds every runtime surface from a loaded configuration.
    ///
    /// Shared by reload and full import so an import never has to write the file
    /// and read it back just to reuse this sequence.
    pub(super) fn apply_loaded_outcome(&mut self, outcome: LoadOutcome) {
        for warning in &outcome.warnings {
            tracing::warn!("{warning}");
        }
        self.read_only = outcome.read_only;
        self.cancel_drag(true);
        self.reset_glint();
        self.config = outcome.config;
        self.state = DockState::default();
        self.schedule_unresolved_check();
        self.motion.reset_items();
        self.apply_motion_config();
        self.advance_icon_generation();
        self.icons = IconMap::new();
        self.close_menu_immediately();
        self.sync_dock_font();
        if !self.config.appearance.icon_pack.is_empty() {
            self.ensure_icon_packs_loaded();
        }
        self.theme = resolve_theme(self.config.appearance.theme);
        self.palette = palette_for(&self.config, self.theme);
        self.manual_hidden = false;
        self.hotkeys_suspended = false;
        self.refresh_glass_state();
        self.relayout_window(self.window_visible);
        self.refresh_fullscreen_state();
        self.sync_window_activatable();
        self.apply_dock_layer_with_force(true);
        self.sync_hotkeys(true);
        self.sync_auto_hide_state();
        self.sync_edge_poll_timer();
        self.rebuild_running_targets();
        self.sync_recycle_poll_timer();
        self.sync_settings_icons_if_open();
        self.animate();
        tracing::info!("configuration reloaded");
    }

    pub(super) fn sync_dock_font(&mut self) {
        self.sync_dock_font_force(false);
    }

    /// Switches to the system fallback renderer before uninstalling or
    /// re-importing an active font so DirectWrite releases the file mapping.
    pub(super) fn release_dock_font_for_ids(&mut self, ids: &[String]) {
        let zh_hit = ids.iter().any(|id| id == self.active_dock_font.as_id());
        let en_hit = ids.iter().any(|id| id == self.active_dock_font_en.as_id());
        if !zh_hit && !en_hit {
            return;
        }
        let next_zh = if zh_hit {
            dock_core::models::DockFont::system()
        } else {
            self.active_dock_font.clone()
        };
        let next_en = if en_hit {
            dock_core::models::DockFont::system()
        } else {
            self.active_dock_font_en.clone()
        };
        self.renderer
            .set_text_backend(Arc::new(crate::text::NativeText::for_dock_fonts(
                &next_zh,
                &next_en,
                &self.font_catalog,
            )));
        self.renderer.trim_caches();
        self.presenter.trim();
        self.active_dock_font = next_zh;
        self.active_dock_font_en = next_en;
    }

    pub(super) fn sync_dock_font_force(&mut self, force: bool) {
        let next_zh = self.config.appearance.dock_font.clone();
        let next_en = self.config.appearance.dock_font_en.clone();
        if !force && next_zh == self.active_dock_font && next_en == self.active_dock_font_en {
            return;
        }
        self.close_menu_immediately();
        self.tray_menu = None;
        let needs_catalog =
            !next_zh.is_system() || (!next_en.is_system() && !next_en.is_follow_zh());
        if needs_catalog && !self.font_catalog_loaded {
            self.font_catalog = load_font_catalog();
            self.font_catalog_loaded = true;
            self.font_catalog_version = self.font_catalog_version.wrapping_add(1);
        }
        self.renderer
            .set_text_backend(Arc::new(crate::text::NativeText::for_dock_fonts(
                &next_zh,
                &next_en,
                &self.font_catalog,
            )));
        self.renderer.trim_caches();
        self.presenter.trim();
        self.active_dock_font = next_zh;
        self.active_dock_font_en = next_en;
    }

    pub(super) fn open_config_dir(&mut self) {
        let directory = self.store.directory();
        if let Err(error) = std::fs::create_dir_all(&directory) {
            self.set_error(format!("无法创建配置目录：{error}"));
            return;
        }
        if let Err(error) = open_path(&directory.to_string_lossy()) {
            self.set_error(format!("无法打开配置目录：{error}"));
        }
    }
}
