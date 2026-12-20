//! Background cloud font catalog refresh, resumable batch downloads, and single-UAC installation.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dock_core::settings_ipc::SettingsFontManageView;
use dock_core::{FontCatalogEntry, LockRecover, ReleaseRouteMode, format_byte_size};
use dock_platform_windows::font_release::{
    FontWorkerBatch, FontWorkerOp, RemoteFontCatalog, apply_batch_with_optional_elevation,
    download_and_stage_font, fetch_cloud_font_catalog, stage_local_font_files,
};
use dock_platform_windows::http::DownloadError;
use dock_platform_windows::{
    fonts_dir_writable, fonts_root, is_elevated, load_cached_cloud_catalog, load_font_catalog,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app::WM_APP_FONT_MANAGE;

const CATALOG_REFRESH_COOLDOWN: Duration = Duration::from_secs(5 * 60);
const MAX_CONCURRENT_FONT_DOWNLOADS: usize = 2;

enum FontTask {
    LoadLocalCatalog,
    RefreshCatalog,
    BatchDownload(Vec<FontCatalogEntry>),
    BatchRemove(Vec<FontCatalogEntry>),
    ImportLocal(Vec<PathBuf>),
}

struct FontManageInner {
    view: SettingsFontManageView,
    route_mode: ReleaseRouteMode,
    catalog_dirty: bool,
    loaded_catalog: Option<Vec<FontCatalogEntry>>,
    local_scan_in_flight: bool,
    cloud_refresh_in_flight: bool,
    removed_ids: Vec<String>,
    last_catalog_refresh: Option<Instant>,
    last_catalog_failed: bool,
}

/// Asynchronous coordinator for cloud font discovery, resumable batch downloads, and merged UAC.
pub(super) struct FontManageService {
    inner: Arc<Mutex<FontManageInner>>,
    tx: Sender<FontTask>,
    cancel_flag: Arc<AtomicBool>,
    owner: isize,
}

impl FontManageService {
    pub(super) fn new(owner: isize, route_mode: ReleaseRouteMode) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let requires_uac = Self::check_requires_uac();
        let cached = load_cached_cloud_catalog();
        let (catalog_tag, catalog_source) = cached
            .as_ref()
            .map(|c| {
                (
                    c.tag.clone(),
                    if c.tag.is_empty() {
                        format!("{} 缓存", c.source.label())
                    } else {
                        format!("{}（{} · 缓存）", c.source.label(), c.tag)
                    },
                )
            })
            .unwrap_or_default();

        let inner = Arc::new(Mutex::new(FontManageInner {
            view: SettingsFontManageView {
                busy: false,
                active_id: String::new(),
                progress: 0,
                status: if requires_uac {
                    "当前安装目录需要管理员权限；批量下载或移除仅需确认一次 UAC。".into()
                } else {
                    "可勾选多套字体批量下载或移除，支持断点续传。".into()
                },
                requires_uac,
                can_cancel: false,
                catalog_loading: false,
                catalog_tag,
                catalog_source,
                catalog_error: String::new(),
                error: String::new(),
            },
            route_mode,
            catalog_dirty: false,
            loaded_catalog: None,
            local_scan_in_flight: false,
            cloud_refresh_in_flight: false,
            removed_ids: Vec::new(),
            last_catalog_refresh: None,
            last_catalog_failed: false,
        }));

        let worker_inner = Arc::clone(&inner);
        let worker_cancel = Arc::clone(&cancel_flag);
        let _ = thread::Builder::new()
            .name("glide-font-manager".into())
            .spawn(move || run_worker(rx, worker_inner, worker_cancel, owner));

        Self {
            inner,
            tx,
            cancel_flag,
            owner,
        }
    }

    pub(super) fn set_route_mode(&self, route_mode: ReleaseRouteMode) {
        let mut guard = self.inner.lock_recover();
        if guard.route_mode == route_mode {
            return;
        }
        guard.route_mode = route_mode;
        guard.last_catalog_refresh = None;
    }

    pub(super) fn snapshot(&self) -> SettingsFontManageView {
        // requires_uac is refreshed at task boundaries by the worker; probing the
        // install directory on every progress snapshot would write/delete a probe
        // file on the UI thread many times per second during a download.
        let guard = self.inner.lock_recover();
        guard.view.clone()
    }

    pub(super) fn take_updates(
        &self,
    ) -> (
        SettingsFontManageView,
        bool,
        Option<Vec<FontCatalogEntry>>,
        Vec<String>,
    ) {
        let mut guard = self.inner.lock_recover();
        let dirty = std::mem::take(&mut guard.catalog_dirty);
        let loaded_catalog = guard.loaded_catalog.take();
        let removed_ids = std::mem::take(&mut guard.removed_ids);
        (guard.view.clone(), dirty, loaded_catalog, removed_ids)
    }

    pub(super) fn request_local_catalog(&self) {
        let should_send = {
            let mut guard = self.inner.lock_recover();
            if guard.local_scan_in_flight {
                false
            } else {
                guard.local_scan_in_flight = true;
                guard.view.catalog_loading = true;
                true
            }
        };
        if should_send {
            notify_owner(self.owner);
            if self.tx.send(FontTask::LoadLocalCatalog).is_err() {
                let mut guard = self.inner.lock_recover();
                guard.local_scan_in_flight = false;
                guard.view.catalog_loading = guard.cloud_refresh_in_flight;
            }
        }
    }

    pub(super) fn refresh_catalog(&self, force: bool) {
        let should_send = {
            let mut guard = self.inner.lock_recover();
            let recent_ok = !force
                && !guard.last_catalog_failed
                && guard
                    .last_catalog_refresh
                    .is_some_and(|at| at.elapsed() < CATALOG_REFRESH_COOLDOWN);
            if guard.cloud_refresh_in_flight || guard.view.busy || recent_ok {
                false
            } else {
                guard.cloud_refresh_in_flight = true;
                guard.view.catalog_loading = true;
                guard.view.catalog_error.clear();
                guard.view.error.clear();
                true
            }
        };
        if should_send {
            notify_owner(self.owner);
            if self.tx.send(FontTask::RefreshCatalog).is_err() {
                let mut guard = self.inner.lock_recover();
                guard.cloud_refresh_in_flight = false;
                guard.view.catalog_loading = guard.local_scan_in_flight;
            }
        }
    }

    pub(super) fn start_batch_download(&self, entries: Vec<FontCatalogEntry>) {
        if entries.is_empty() {
            return;
        }
        {
            let mut guard = self.inner.lock_recover();
            if guard.view.busy {
                return;
            }
            self.cancel_flag.store(false, Ordering::Relaxed);
            guard.view.busy = true;
            guard.view.can_cancel = true;
            guard.view.error.clear();
            guard.view.active_id = if entries.len() == 1 {
                entries[0].id.clone()
            } else {
                "batch".into()
            };
            guard.view.progress = 2;
            guard.view.status = if entries.len() == 1 {
                format!("准备下载字体：{}…", entries[0].name)
            } else {
                format!("准备批量下载 {} 套字体…", entries.len())
            };
        }
        notify_owner(self.owner);
        let _ = self.tx.send(FontTask::BatchDownload(entries));
    }

    pub(super) fn start_batch_remove(&self, entries: Vec<FontCatalogEntry>) {
        if entries.is_empty() {
            return;
        }
        {
            let mut guard = self.inner.lock_recover();
            if guard.view.busy {
                return;
            }
            guard.view.busy = true;
            guard.view.can_cancel = false;
            guard.view.error.clear();
            guard.view.active_id = if entries.len() == 1 {
                entries[0].id.clone()
            } else {
                "batch".into()
            };
            guard.view.progress = 25;
            guard.view.status = if entries.len() == 1 {
                format!("准备移除字体：{}…", entries[0].name)
            } else {
                format!("准备批量移除 {} 套字体…", entries.len())
            };
        }
        notify_owner(self.owner);
        let _ = self.tx.send(FontTask::BatchRemove(entries));
    }

    pub(super) fn start_local_import(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        {
            let mut guard = self.inner.lock_recover();
            if guard.view.busy {
                return;
            }
            guard.view.busy = true;
            guard.view.can_cancel = false;
            guard.view.error.clear();
            guard.view.active_id = "local-import".into();
            guard.view.progress = 15;
            guard.view.status = if paths.len() == 1 {
                "正在检验并导入本地字体…".into()
            } else {
                format!("正在检验并导入 {} 个本地字体文件…", paths.len())
            };
        }
        notify_owner(self.owner);
        let _ = self.tx.send(FontTask::ImportLocal(paths));
    }

    pub(super) fn cancel(&self) {
        let should_notify = {
            let mut guard = self.inner.lock_recover();
            if !guard.view.busy || !guard.view.can_cancel {
                false
            } else {
                self.cancel_flag.store(true, Ordering::Relaxed);
                guard.view.can_cancel = false;
                guard.view.status = "正在取消下载（将保留已下载断点）…".into();
                true
            }
        };
        if should_notify {
            notify_owner(self.owner);
        }
    }

    fn check_requires_uac() -> bool {
        !is_elevated() && !fonts_dir_writable(&target_fonts_root())
    }
}

fn target_fonts_root() -> PathBuf {
    fonts_root().unwrap_or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("assets").join("fonts")))
            .unwrap_or_else(|| PathBuf::from("assets").join("fonts"))
    })
}

fn run_worker(
    rx: Receiver<FontTask>,
    inner: Arc<Mutex<FontManageInner>>,
    cancel_flag: Arc<AtomicBool>,
    owner: isize,
) {
    while let Ok(task) = rx.recv() {
        match task {
            FontTask::LoadLocalCatalog => handle_load_local_catalog(&inner, owner),
            FontTask::RefreshCatalog => handle_refresh_catalog(&inner, owner),
            FontTask::BatchDownload(entries) => {
                handle_batch_download(entries, &inner, &cancel_flag, owner);
            }
            FontTask::BatchRemove(entries) => handle_batch_remove(entries, &inner, owner),
            FontTask::ImportLocal(paths) => handle_local_import(paths, &inner, owner),
        }
    }
}

fn handle_load_local_catalog(inner: &Arc<Mutex<FontManageInner>>, owner: isize) {
    let catalog = load_font_catalog();
    {
        let mut guard = inner.lock_recover();
        guard.loaded_catalog = Some(catalog);
        guard.catalog_dirty = true;
        guard.local_scan_in_flight = false;
        guard.view.catalog_loading = guard.cloud_refresh_in_flight;
    }
    notify_owner(owner);
}

fn handle_refresh_catalog(inner: &Arc<Mutex<FontManageInner>>, owner: isize) {
    let route_mode = inner.lock_recover().route_mode;
    let fetch_result = fetch_cloud_font_catalog(route_mode);
    // Load the merged local + cached cloud catalog off the UI thread and without
    // holding the mutex during disk I/O.
    let catalog = load_font_catalog();
    match fetch_result {
        Ok(remote) => {
            {
                let mut guard = inner.lock_recover();
                guard.last_catalog_refresh = Some(Instant::now());
                guard.last_catalog_failed = false;
                guard.cloud_refresh_in_flight = false;
                guard.view.catalog_loading = guard.local_scan_in_flight;
                guard.view.catalog_tag = remote.tag.clone();
                guard.view.catalog_source = format!(
                    "{}（{} ms）",
                    remote.source.label(),
                    remote.elapsed.as_millis().max(1)
                );
                guard.view.catalog_error.clear();
                guard.loaded_catalog = Some(catalog);
                guard.catalog_dirty = true;
            }
            notify_owner(owner);
        }
        Err(error) => {
            {
                let mut guard = inner.lock_recover();
                guard.last_catalog_refresh = Some(Instant::now());
                guard.last_catalog_failed = true;
                guard.cloud_refresh_in_flight = false;
                guard.view.catalog_loading = guard.local_scan_in_flight;
                guard.view.catalog_error = error;
                guard.loaded_catalog = Some(catalog);
                guard.catalog_dirty = true;
            }
            notify_owner(owner);
        }
    }
}

#[derive(Clone, Default)]
struct SlotProgress {
    received: u64,
    total: u64,
    bytes_per_sec: u64,
    done: bool,
    active_name: String,
    resumed: bool,
}

fn handle_batch_download(
    mut entries: Vec<FontCatalogEntry>,
    inner: &Arc<Mutex<FontManageInner>>,
    cancel_flag: &Arc<AtomicBool>,
    owner: isize,
) {
    let route_mode = inner.lock_recover().route_mode;
    let cached_remote = load_cached_cloud_catalog().map(|c| RemoteFontCatalog {
        source: c.source,
        tag: c.tag,
        catalog: c.catalog,
        elapsed: Duration::ZERO,
    });

    let needs_refresh = cached_remote.as_ref().is_none()
        || entries
            .iter()
            .any(|entry| entry.sha256.is_empty() || entry.archive.is_empty());

    let remote = if !needs_refresh {
        cached_remote.unwrap()
    } else {
        update_progress(
            inner,
            owner,
            5,
            "正在获取云端字体目录（won114514/fonts）…".into(),
        );
        match fetch_cloud_font_catalog(route_mode) {
            Ok(fresh) => {
                let catalog = load_font_catalog();
                {
                    let mut guard = inner.lock_recover();
                    guard.last_catalog_refresh = Some(Instant::now());
                    guard.last_catalog_failed = false;
                    guard.view.catalog_tag = fresh.tag.clone();
                    guard.view.catalog_source = format!(
                        "{}（{} ms）",
                        fresh.source.label(),
                        fresh.elapsed.as_millis().max(1)
                    );
                    guard.view.catalog_error.clear();
                    guard.loaded_catalog = Some(catalog);
                    guard.catalog_dirty = true;
                }
                fresh
            }
            Err(error) => {
                let err_msg = format!("无法获取云端字体目录：{error}");
                finish_task(
                    inner,
                    owner,
                    0,
                    err_msg.clone(),
                    Some(err_msg),
                    false,
                    Vec::new(),
                );
                return;
            }
        }
    };

    for entry in &mut entries {
        if let Some(cloud_entry) = remote.find_entry(&entry.id) {
            *entry = cloud_entry.clone();
        }
    }

    if cancel_flag.load(Ordering::Relaxed) {
        finish_task(
            inner,
            owner,
            0,
            "已取消字体下载（已保留断点，下次可继续）。".into(),
            None,
            false,
            Vec::new(),
        );
        return;
    }

    let staging_root = std::env::temp_dir().join(format!(
        "glide-dock-font-stage-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let total_count = entries.len();
    let initial_slots: Vec<SlotProgress> = entries
        .iter()
        .map(|entry| SlotProgress {
            total: entry.archive_bytes,
            ..Default::default()
        })
        .collect();
    let slots = Arc::new(Mutex::new(initial_slots));
    let next_index = Arc::new(Mutex::new(0usize));
    let last_ui_emit = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
    type StagedFontResults = Vec<(usize, FontCatalogEntry, Result<PathBuf, DownloadError>)>;
    let results: Arc<Mutex<StagedFontResults>> =
        Arc::new(Mutex::new(Vec::with_capacity(total_count)));

    let workers = total_count.clamp(1, MAX_CONCURRENT_FONT_DOWNLOADS);
    thread::scope(|scope| {
        for _ in 0..workers {
            let entries_ref = &entries;
            let remote_ref = &remote;
            let staging_ref = &staging_root;
            let slots = Arc::clone(&slots);
            let next_index = Arc::clone(&next_index);
            let last_ui_emit = Arc::clone(&last_ui_emit);
            let results = Arc::clone(&results);
            let cancel = cancel_flag.as_ref();

            scope.spawn(move || {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let index = {
                        let mut idx_guard = next_index.lock_recover();
                        if *idx_guard >= entries_ref.len() {
                            break;
                        }
                        let current = *idx_guard;
                        *idx_guard += 1;
                        current
                    };

                    let entry = &entries_ref[index];
                    {
                        let mut s_guard = slots.lock_recover();
                        s_guard[index].active_name = entry.name.clone();
                    }

                    let stage_res = download_and_stage_font(
                        &remote_ref.tag,
                        remote_ref.source,
                        entry,
                        staging_ref,
                        route_mode,
                        Some(cancel),
                        |progress| {
                            let summary = {
                                let mut s_guard = slots.lock_recover();
                                let slot = &mut s_guard[index];
                                slot.received = progress.received;
                                if progress.total > 0 {
                                    slot.total = progress.total;
                                }
                                slot.bytes_per_sec = progress.bytes_per_sec;
                                slot.resumed = progress.resumed;

                                let mut completed = 0usize;
                                let mut sum_received = 0u64;
                                let mut sum_total = 0u64;
                                let mut sum_speed = 0u64;
                                for item in s_guard.iter() {
                                    if item.done {
                                        completed += 1;
                                    }
                                    sum_received = sum_received.saturating_add(item.received);
                                    sum_total =
                                        sum_total.saturating_add(item.total.max(item.received));
                                    if !item.done {
                                        sum_speed = sum_speed.saturating_add(item.bytes_per_sec);
                                    }
                                }
                                let pct = sum_received
                                    .saturating_mul(100)
                                    .checked_div(sum_total)
                                    .map_or_else(
                                        || ((completed * 100 / total_count).min(99)) as u8,
                                        |p| p.min(99) as u8,
                                    );
                                let speed_str = if sum_speed > 0 {
                                    format!(" · {}/s", format_byte_size(sum_speed))
                                } else {
                                    String::new()
                                };
                                let resume_note =
                                    if progress.resumed { "（续传）" } else { "" };
                                let msg = if total_count == 1 {
                                    format!(
                                        "正在从 {} 下载{} {}（{pct}%{speed_str}）",
                                        progress.source.label(),
                                        resume_note,
                                        entry.name
                                    )
                                } else {
                                    format!(
                                        "正在从 {} 下载（{}/{total_count}）{} · {pct}%{speed_str}",
                                        progress.source.label(),
                                        (completed + 1).min(total_count),
                                        entry.name
                                    )
                                };
                                (pct, msg)
                            };

                            let should_emit = {
                                let mut emit_guard = last_ui_emit.lock_recover();
                                if emit_guard.elapsed() >= Duration::from_millis(120) {
                                    *emit_guard = Instant::now();
                                    true
                                } else {
                                    false
                                }
                            };
                            if should_emit {
                                let mapped = 6 + (u16::from(summary.0) * 80 / 100) as i32;
                                update_progress(inner, owner, mapped, summary.1);
                            }
                        },
                    );

                    {
                        let mut s_guard = slots.lock_recover();
                        s_guard[index].done = true;
                        s_guard[index].bytes_per_sec = 0;
                        if stage_res.is_ok() && s_guard[index].total > 0 {
                            s_guard[index].received = s_guard[index].total;
                        }
                    }
                    results
                        .lock_recover()
                        .push((index, entry.clone(), stage_res));
                }
            });
        }
    });

    if cancel_flag.load(Ordering::Relaxed) {
        let _ = fs::remove_dir_all(&staging_root);
        finish_task(
            inner,
            owner,
            0,
            "已取消字体下载（已保留断点，下次可继续）。".into(),
            None,
            false,
            Vec::new(),
        );
        return;
    }

    let mut collected = std::mem::take(&mut *results.lock_recover());
    collected.sort_by_key(|(idx, _, _)| *idx);

    let mut ops = Vec::new();
    let mut staged_names = Vec::new();
    let mut failures = Vec::new();

    for (_, entry, res) in collected {
        match res {
            Ok(staged_dir) => {
                staged_names.push(entry.name);
                ops.push(FontWorkerOp::Install {
                    dir: entry.dir,
                    staged_dir,
                });
            }
            Err(DownloadError::Cancelled) => {
                let _ = fs::remove_dir_all(&staging_root);
                finish_task(
                    inner,
                    owner,
                    0,
                    "已取消字体下载（已保留断点，下次可继续）。".into(),
                    None,
                    false,
                    Vec::new(),
                );
                return;
            }
            Err(DownloadError::Failed(err)) => {
                failures.push(format!("{}：{err}", entry.name));
            }
        }
    }

    if ops.is_empty() {
        let _ = fs::remove_dir_all(&staging_root);
        let err_msg = format!("下载字体失败：{}", failures.join("；"));
        finish_task(
            inner,
            owner,
            0,
            err_msg.clone(),
            Some(err_msg),
            false,
            Vec::new(),
        );
        return;
    }

    {
        let mut guard = inner.lock_recover();
        guard.view.can_cancel = false;
    }

    let target_root = target_fonts_root();
    let needs_uac = !is_elevated() && !fonts_dir_writable(&target_root);
    update_progress(
        inner,
        owner,
        92,
        if needs_uac {
            if ops.len() == 1 {
                format!("正在请求 Windows UAC 管理员权限以安装 {}…", staged_names[0])
            } else {
                format!(
                    "正在请求一次 Windows UAC 管理员权限以安装 {} 套字体…",
                    ops.len()
                )
            }
        } else if ops.len() == 1 {
            format!("正在安装字体 {}…", staged_names[0])
        } else {
            format!("正在安装 {} 套字体…", ops.len())
        },
    );

    let install_res = apply_batch_with_optional_elevation(FontWorkerBatch {
        target_root,
        operations: ops,
    });
    let _ = fs::remove_dir_all(&staging_root);

    match install_res {
        Ok(()) => {
            let status = if failures.is_empty() {
                if staged_names.len() == 1 {
                    format!("字体包 {} 已安装就绪。", staged_names[0])
                } else {
                    format!("已批量安装 {} 套字体包。", staged_names.len())
                }
            } else {
                format!(
                    "已安装 {} 套字体；{} 套下载失败（{}）。",
                    staged_names.len(),
                    failures.len(),
                    failures.join("；")
                )
            };
            let partial_err = (!failures.is_empty()).then(|| status.clone());
            finish_task(inner, owner, 100, status, partial_err, true, Vec::new());
        }
        Err(error) => finish_task(
            inner,
            owner,
            0,
            error.clone(),
            Some(error),
            false,
            Vec::new(),
        ),
    }
}

fn handle_local_import(paths: Vec<PathBuf>, inner: &Arc<Mutex<FontManageInner>>, owner: isize) {
    let staging_root = std::env::temp_dir().join(format!(
        "glide-dock-local-font-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let staged = match stage_local_font_files(&paths, &staging_root) {
        Ok(items) => items,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_root);
            finish_task(
                inner,
                owner,
                0,
                error.clone(),
                Some(error),
                false,
                Vec::new(),
            );
            return;
        }
    };

    let target_root = target_fonts_root();
    let needs_uac = !is_elevated() && !fonts_dir_writable(&target_root);
    let count = staged.len();
    let names: Vec<String> = staged.iter().map(|(e, _)| e.name.clone()).collect();
    update_progress(
        inner,
        owner,
        75,
        if needs_uac {
            format!("正在请求管理员权限以导入 {count} 套本地字体…")
        } else {
            format!("正在导入 {count} 套本地字体…")
        },
    );

    let operations = staged
        .into_iter()
        .map(|(entry, staged_dir)| FontWorkerOp::Install {
            dir: entry.dir,
            staged_dir,
        })
        .collect();

    let install_res = apply_batch_with_optional_elevation(FontWorkerBatch {
        target_root,
        operations,
    });
    let _ = fs::remove_dir_all(&staging_root);

    match install_res {
        Ok(()) => finish_task(
            inner,
            owner,
            100,
            if count == 1 {
                format!("已导入本地字体：{}。", names[0])
            } else {
                format!("已导入 {count} 套本地字体。")
            },
            None,
            true,
            Vec::new(),
        ),
        Err(error) => finish_task(
            inner,
            owner,
            0,
            error.clone(),
            Some(error),
            false,
            Vec::new(),
        ),
    }
}

fn handle_batch_remove(
    entries: Vec<FontCatalogEntry>,
    inner: &Arc<Mutex<FontManageInner>>,
    owner: isize,
) {
    let target_root = target_fonts_root();
    let needs_uac = !is_elevated() && !fonts_dir_writable(&target_root);
    let count = entries.len();
    update_progress(
        inner,
        owner,
        55,
        if needs_uac {
            if count == 1 {
                format!("正在请求 Windows UAC 管理员权限以移除 {}…", entries[0].name)
            } else {
                format!("正在请求一次 Windows UAC 管理员权限以移除 {count} 套字体…")
            }
        } else if count == 1 {
            format!("正在移除字体 {}…", entries[0].name)
        } else {
            format!("正在移除 {count} 套字体…")
        },
    );

    let operations = entries
        .iter()
        .map(|entry| FontWorkerOp::Remove {
            dir: entry.dir.clone(),
        })
        .collect();
    let removed_ids: Vec<String> = entries.iter().map(|entry| entry.id.clone()).collect();

    match apply_batch_with_optional_elevation(FontWorkerBatch {
        target_root,
        operations,
    }) {
        Ok(()) => finish_task(
            inner,
            owner,
            100,
            if count == 1 {
                format!("已移除字体包 {}。", entries[0].name)
            } else {
                format!("已批量移除 {count} 套字体包。")
            },
            None,
            true,
            removed_ids,
        ),
        Err(error) => finish_task(
            inner,
            owner,
            0,
            error.clone(),
            Some(error),
            false,
            Vec::new(),
        ),
    }
}

fn update_progress(
    inner: &Arc<Mutex<FontManageInner>>,
    owner: isize,
    progress: i32,
    status: String,
) {
    {
        let mut guard = inner.lock_recover();
        guard.view.progress = progress;
        guard.view.status = status;
    }
    notify_owner(owner);
}

fn finish_task(
    inner: &Arc<Mutex<FontManageInner>>,
    owner: isize,
    progress: i32,
    status: String,
    error: Option<String>,
    catalog_dirty: bool,
    removed_ids: Vec<String>,
) {
    let loaded_catalog = catalog_dirty.then(load_font_catalog);
    {
        let mut guard = inner.lock_recover();
        guard.view.busy = false;
        guard.view.can_cancel = false;
        guard.view.active_id.clear();
        guard.view.progress = progress;
        guard.view.status = status;
        guard.view.error = error.unwrap_or_default();
        guard.view.requires_uac = FontManageService::check_requires_uac();
        if catalog_dirty {
            guard.loaded_catalog = loaded_catalog;
            guard.catalog_dirty = true;
        }
        if !removed_ids.is_empty() {
            guard.removed_ids.extend(removed_ids);
        }
    }
    notify_owner(owner);
}

fn notify_owner(owner: isize) {
    if owner != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(owner as *mut _)),
                WM_APP_FONT_MANAGE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_service() -> (FontManageService, Receiver<FontTask>) {
        let (tx, rx) = mpsc::channel();
        let inner = Arc::new(Mutex::new(FontManageInner {
            view: SettingsFontManageView::default(),
            route_mode: ReleaseRouteMode::Smart,
            catalog_dirty: false,
            loaded_catalog: None,
            local_scan_in_flight: false,
            cloud_refresh_in_flight: false,
            removed_ids: Vec::new(),
            last_catalog_refresh: None,
            last_catalog_failed: false,
        }));
        (
            FontManageService {
                inner,
                tx,
                cancel_flag: Arc::new(AtomicBool::new(false)),
                owner: 0,
            },
            rx,
        )
    }

    #[test]
    fn local_scan_coalesces_and_does_not_block_cloud_refresh() {
        let (service, rx) = test_service();
        service.request_local_catalog();
        service.request_local_catalog();
        service.refresh_catalog(false);
        service.refresh_catalog(false);

        assert!(matches!(rx.try_recv(), Ok(FontTask::LoadLocalCatalog)));
        assert!(matches!(rx.try_recv(), Ok(FontTask::RefreshCatalog)));
        assert!(rx.try_recv().is_err());

        let snapshot = service.snapshot();
        assert!(snapshot.catalog_loading);
    }

    #[test]
    fn catalog_loading_clears_only_after_both_scans_finish() {
        let (service, _rx) = test_service();
        service.request_local_catalog();
        service.refresh_catalog(false);

        {
            let mut guard = service.inner.lock_recover();
            guard.local_scan_in_flight = false;
            guard.view.catalog_loading = guard.cloud_refresh_in_flight;
            assert!(guard.view.catalog_loading);
            guard.cloud_refresh_in_flight = false;
            guard.view.catalog_loading = guard.local_scan_in_flight;
            assert!(!guard.view.catalog_loading);
        }
    }
}
