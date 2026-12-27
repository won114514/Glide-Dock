//! Background local icon pack management and non-blocking custom icon picker.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use dock_core::LockRecover;
use dock_core::settings_ipc::SettingsIconManageView;
use dock_platform_windows::{
    ComGuard, InstalledIconPack, delete_icon_pack, import_custom_icon_file,
    import_icon_pack_from_folder, import_icon_pack_from_zip, pick_custom_icon_file,
    scan_installed_icon_packs,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app::{WM_APP_ICON_MANAGE, WM_APP_ICON_PICKED};

enum IconTask {
    ScanPacks { notify_toast: bool },
    ImportFolder(PathBuf),
    ImportZip(PathBuf),
    DeletePack(String),
    ImportCustomIcon { item_id: u32, source: PathBuf },
}

/// Completed updates drained by the UI thread upon [`WM_APP_ICON_MANAGE`].
pub(crate) struct IconManageUpdates {
    pub(crate) view: SettingsIconManageView,
    pub(crate) loaded_packs: Option<Vec<InstalledIconPack>>,
    pub(crate) imported_pack_id: Option<String>,
    pub(crate) deleted_pack_id: Option<String>,
    pub(crate) imported_custom: Vec<(u32, String)>,
    pub(crate) toast: Option<(String, bool)>,
}

struct IconManageInner {
    view: SettingsIconManageView,
    loaded_packs: Option<Vec<InstalledIconPack>>,
    imported_pack_id: Option<String>,
    deleted_pack_id: Option<String>,
    imported_custom: Vec<(u32, String)>,
    toast: Option<(String, bool)>,
}

/// Asynchronous coordinator for scanning, importing, deleting icon packs and
/// validating/copying standalone custom icon files under `%APPDATA%\Glide-Dock\icons`.
pub(super) struct IconManageService {
    inner: Arc<Mutex<IconManageInner>>,
    tx: Sender<IconTask>,
}

impl IconManageService {
    pub(super) fn new(owner: isize, active_pack_id: String) -> Self {
        let (tx, rx) = mpsc::channel();
        let icons_dir = dock_storage::icons_dir().to_string_lossy().into_owned();
        let inner = Arc::new(Mutex::new(IconManageInner {
            view: SettingsIconManageView {
                busy: false,
                status: String::new(),
                error: String::new(),
                active_pack_id,
                icons_dir,
            },
            loaded_packs: None,
            imported_pack_id: None,
            deleted_pack_id: None,
            imported_custom: Vec::new(),
            toast: None,
        }));

        let worker_inner = Arc::clone(&inner);
        let spawn = thread::Builder::new()
            .name("glide-icon-manager".to_string())
            .spawn(move || run_worker(rx, worker_inner, owner));
        if let Err(error) = spawn {
            tracing::error!(%error, "failed to spawn icon manager worker");
        }
        Self { inner, tx }
    }

    pub(super) fn snapshot(&self, active_pack_id: &str) -> SettingsIconManageView {
        let mut guard = self.inner.lock_recover();
        guard.view.active_pack_id = active_pack_id.to_string();
        guard.view.clone()
    }

    pub(super) fn take_updates(&self, active_pack_id: &str) -> IconManageUpdates {
        let mut guard = self.inner.lock_recover();
        guard.view.active_pack_id = active_pack_id.to_string();
        IconManageUpdates {
            view: guard.view.clone(),
            loaded_packs: guard.loaded_packs.take(),
            imported_pack_id: guard.imported_pack_id.take(),
            deleted_pack_id: guard.deleted_pack_id.take(),
            imported_custom: std::mem::take(&mut guard.imported_custom),
            toast: guard.toast.take(),
        }
    }

    pub(super) fn scan_packs(&self, notify_toast: bool) {
        let _ = self.tx.send(IconTask::ScanPacks { notify_toast });
    }

    pub(super) fn import_folder(&self, path: PathBuf) {
        let mut guard = self.inner.lock_recover();
        guard.view.busy = true;
        guard.view.error.clear();
        guard.view.status = "正在导入图标包文件夹…".to_string();
        drop(guard);
        let _ = self.tx.send(IconTask::ImportFolder(path));
    }

    pub(super) fn import_zip(&self, path: PathBuf) {
        let mut guard = self.inner.lock_recover();
        guard.view.busy = true;
        guard.view.error.clear();
        guard.view.status = "正在解压并校验 ZIP 图标包…".to_string();
        drop(guard);
        let _ = self.tx.send(IconTask::ImportZip(path));
    }

    pub(super) fn delete_pack(&self, pack_id: String) {
        let mut guard = self.inner.lock_recover();
        guard.view.busy = true;
        guard.view.error.clear();
        guard.view.status = "正在删除图标包…".to_string();
        drop(guard);
        let _ = self.tx.send(IconTask::DeletePack(pack_id));
    }

    pub(super) fn import_custom_icon(&self, item_id: u32, source: PathBuf) {
        let mut guard = self.inner.lock_recover();
        guard.view.busy = true;
        guard.view.error.clear();
        guard.view.status = "正在校验并导入自定义图标…".to_string();
        drop(guard);
        let _ = self.tx.send(IconTask::ImportCustomIcon { item_id, source });
    }
}

fn post_notify(owner: isize, msg: u32) {
    if owner == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(owner as *mut _)), msg, WPARAM(0), LPARAM(0));
    }
}

fn run_worker(rx: Receiver<IconTask>, inner: Arc<Mutex<IconManageInner>>, owner: isize) {
    let mut com: Option<ComGuard> = None;
    let packs_dir = dock_storage::icon_packs_dir();
    let custom_dir = dock_storage::custom_icons_dir();

    while let Ok(task) = rx.recv() {
        match task {
            IconTask::ScanPacks { notify_toast } => {
                let packs = scan_installed_icon_packs(&packs_dir);
                {
                    let mut guard = inner.lock_recover();
                    guard.view.busy = false;
                    guard.view.status.clear();
                    guard.view.error.clear();
                    if notify_toast {
                        guard.toast = Some((format!("已刷新，共 {} 套图标包", packs.len()), true));
                    }
                    guard.loaded_packs = Some(packs);
                }
                post_notify(owner, WM_APP_ICON_MANAGE);
            }
            IconTask::ImportFolder(source_dir) => {
                post_notify(owner, WM_APP_ICON_MANAGE);
                let result = import_icon_pack_from_folder(&source_dir, &packs_dir);
                let packs = scan_installed_icon_packs(&packs_dir);
                {
                    let mut guard = inner.lock_recover();
                    guard.view.busy = false;
                    guard.loaded_packs = Some(packs);
                    match result {
                        Ok(pack) => {
                            let id = pack.index.manifest().id.clone();
                            let msg = format!(
                                "已导入图标包「{}」（{} 个图标）",
                                pack.index.manifest().name,
                                pack.index.files().len()
                            );
                            guard.imported_pack_id = Some(id);
                            guard.view.status = msg.clone();
                            guard.view.error.clear();
                            guard.toast = Some((msg, true));
                        }
                        Err(error) => {
                            guard.view.status.clear();
                            guard.view.error = error.clone();
                            guard.toast = Some((error, false));
                        }
                    }
                }
                post_notify(owner, WM_APP_ICON_MANAGE);
            }
            IconTask::ImportZip(zip_path) => {
                post_notify(owner, WM_APP_ICON_MANAGE);
                let result = import_icon_pack_from_zip(&zip_path, &packs_dir);
                let packs = scan_installed_icon_packs(&packs_dir);
                {
                    let mut guard = inner.lock_recover();
                    guard.view.busy = false;
                    guard.loaded_packs = Some(packs);
                    match result {
                        Ok(pack) => {
                            let id = pack.index.manifest().id.clone();
                            let msg = format!(
                                "已导入图标包「{}」（{} 个图标）",
                                pack.index.manifest().name,
                                pack.index.files().len()
                            );
                            guard.imported_pack_id = Some(id);
                            guard.view.status = msg.clone();
                            guard.view.error.clear();
                            guard.toast = Some((msg, true));
                        }
                        Err(error) => {
                            guard.view.status.clear();
                            guard.view.error = error.clone();
                            guard.toast = Some((error, false));
                        }
                    }
                }
                post_notify(owner, WM_APP_ICON_MANAGE);
            }
            IconTask::DeletePack(pack_id) => {
                post_notify(owner, WM_APP_ICON_MANAGE);
                let result = delete_icon_pack(&packs_dir, &pack_id);
                let packs = scan_installed_icon_packs(&packs_dir);
                {
                    let mut guard = inner.lock_recover();
                    guard.view.busy = false;
                    guard.loaded_packs = Some(packs);
                    match result {
                        Ok(()) => {
                            let msg = "已删除图标包".to_string();
                            guard.deleted_pack_id = Some(pack_id);
                            guard.view.status = msg.clone();
                            guard.view.error.clear();
                            guard.toast = Some((msg, true));
                        }
                        Err(error) => {
                            guard.view.status.clear();
                            guard.view.error = error.clone();
                            guard.toast = Some((error, false));
                        }
                    }
                }
                post_notify(owner, WM_APP_ICON_MANAGE);
            }
            IconTask::ImportCustomIcon { item_id, source } => {
                let _ = com.get_or_insert_with(ComGuard::sta);
                post_notify(owner, WM_APP_ICON_MANAGE);
                let result = import_custom_icon_file(&source, &custom_dir);
                {
                    let mut guard = inner.lock_recover();
                    guard.view.busy = false;
                    match result {
                        Ok(icon_ref) => {
                            let msg = "自定义图标已应用".to_string();
                            guard.imported_custom.push((item_id, icon_ref));
                            guard.view.status = msg.clone();
                            guard.view.error.clear();
                            guard.toast = Some((msg, true));
                        }
                        Err(error) => {
                            guard.view.status.clear();
                            guard.view.error = error.clone();
                            guard.toast = Some((error, false));
                        }
                    }
                }
                post_notify(owner, WM_APP_ICON_MANAGE);
            }
        }
    }
}

type PickResult = (u32, Result<Option<String>, String>);

/// Non-blocking single-file custom icon picker launched from Dock context menus.
///
/// Running `IFileOpenDialog` on a dedicated STA thread ensures the Dock message
/// loop and `WM_COPYDATA` stay responsive while the dialog is open.
pub(super) struct IconPickerService {
    owner: isize,
    in_flight: Arc<AtomicBool>,
    results: Arc<Mutex<Vec<PickResult>>>,
}

impl IconPickerService {
    pub(super) fn new(owner: isize) -> Self {
        Self {
            owner,
            in_flight: Arc::new(AtomicBool::new(false)),
            results: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Opens the native picker for `item_id` unless a picker dialog is already open.
    pub(super) fn pick_for_item(&self, item_id: u32) -> bool {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        let owner = self.owner;
        let in_flight = Arc::clone(&self.in_flight);
        let results = Arc::clone(&self.results);
        let custom_dir = dock_storage::custom_icons_dir();
        let spawn = thread::Builder::new()
            .name("glide-dock-icon-picker".to_string())
            .spawn(move || {
                let _com = ComGuard::sta();
                let outcome = match pick_custom_icon_file(HWND::default(), None) {
                    Ok(Some(path)) => import_custom_icon_file(&path, &custom_dir).map(Some),
                    Ok(None) => Ok(None),
                    Err(error) => Err(error),
                };
                results.lock_recover().push((item_id, outcome));
                in_flight.store(false, Ordering::Release);
                post_notify(owner, WM_APP_ICON_PICKED);
            });
        if let Err(error) = spawn {
            self.in_flight.store(false, Ordering::Release);
            tracing::error!(%error, "failed to spawn icon picker thread");
            return false;
        }
        true
    }

    pub(super) fn drain(&self) -> Vec<(u32, Result<Option<String>, String>)> {
        std::mem::take(&mut *self.results.lock_recover())
    }
}
