//! Background Release font download, removal, and UAC elevation service for Settings UI.

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use dock_core::settings_ipc::SettingsFontManageView;
use dock_core::{FontCatalogEntry, LockRecover, ReleaseRouteMode};
use dock_platform_windows::font_release::{
    FontWorkerAction, RemoteFontManifest, apply_with_optional_elevation,
    download_and_extract_font_with_route, fetch_remote_font_manifest_with_route,
};
use dock_platform_windows::{fonts_dir_writable, fonts_root, is_elevated};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app::WM_APP_FONT_MANAGE;

enum FontTask {
    Download(FontCatalogEntry),
    Remove(FontCatalogEntry),
}

struct FontManageInner {
    view: SettingsFontManageView,
    manifest: Option<RemoteFontManifest>,
    route_mode: ReleaseRouteMode,
    catalog_dirty: bool,
    removed_id: Option<String>,
}

/// Asynchronous coordinator for installing/removing font packs from Release.
pub(super) struct FontManageService {
    inner: Arc<Mutex<FontManageInner>>,
    tx: Sender<FontTask>,
    owner: isize,
}

impl FontManageService {
    pub(super) fn new(owner: isize, route_mode: ReleaseRouteMode) -> Self {
        let (tx, rx) = mpsc::channel();
        let requires_uac = Self::check_requires_uac();
        let inner = Arc::new(Mutex::new(FontManageInner {
            view: SettingsFontManageView {
                busy: false,
                active_id: String::new(),
                progress: 0,
                status: if requires_uac {
                    "当前安装目录需要管理员权限，安装或删除字体时会请求 Windows UAC 确认。".into()
                } else {
                    "可从 Release 按需下载或移除开源中英文字体包。".into()
                },
                requires_uac,
            },
            manifest: None,
            route_mode,
            catalog_dirty: false,
            removed_id: None,
        }));
        let worker_inner = Arc::clone(&inner);
        let _ = thread::Builder::new()
            .name("glide-font-manager".into())
            .spawn(move || run_worker(rx, worker_inner, owner));
        Self { inner, tx, owner }
    }

    pub(super) fn set_route_mode(&self, route_mode: ReleaseRouteMode) {
        let mut guard = self.inner.lock_recover();
        if guard.route_mode == route_mode {
            return;
        }
        guard.route_mode = route_mode;
        guard.manifest = None;
    }

    pub(super) fn snapshot(&self) -> SettingsFontManageView {
        let requires_uac = Self::check_requires_uac();
        let mut guard = self.inner.lock_recover();
        guard.view.requires_uac = requires_uac;
        guard.view.clone()
    }

    pub(super) fn take_updates(&self) -> (SettingsFontManageView, bool, Option<String>) {
        let requires_uac = Self::check_requires_uac();
        let mut guard = self.inner.lock_recover();
        guard.view.requires_uac = requires_uac;
        let dirty = std::mem::take(&mut guard.catalog_dirty);
        let removed_id = guard.removed_id.take();
        (guard.view.clone(), dirty, removed_id)
    }

    pub(super) fn start_download(&self, entry: FontCatalogEntry) {
        {
            let mut guard = self.inner.lock_recover();
            if guard.view.busy {
                return;
            }
            guard.view.busy = true;
            guard.view.active_id = entry.id.clone();
            guard.view.progress = 2;
            guard.view.status = format!("准备下载字体：{}…", entry.name);
        }
        notify_owner(self.owner);
        let _ = self.tx.send(FontTask::Download(entry));
    }

    pub(super) fn start_remove(&self, entry: FontCatalogEntry) {
        {
            let mut guard = self.inner.lock_recover();
            if guard.view.busy {
                return;
            }
            guard.view.busy = true;
            guard.view.active_id = entry.id.clone();
            guard.view.progress = 25;
            guard.view.status = format!("准备移除字体：{}…", entry.name);
        }
        notify_owner(self.owner);
        let _ = self.tx.send(FontTask::Remove(entry));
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

fn run_worker(rx: Receiver<FontTask>, inner: Arc<Mutex<FontManageInner>>, owner: isize) {
    while let Ok(task) = rx.recv() {
        match task {
            FontTask::Download(entry) => handle_download(entry, &inner, owner),
            FontTask::Remove(entry) => handle_remove(entry, &inner, owner),
        }
    }
}

fn handle_download(entry: FontCatalogEntry, inner: &Arc<Mutex<FontManageInner>>, owner: isize) {
    let (cached, route_mode) = {
        let guard = inner.lock_recover();
        (guard.manifest.clone(), guard.route_mode)
    };
    let remote = {
        if let Some(manifest) = cached {
            Ok(manifest)
        } else {
            update_progress(inner, owner, 5, "正在获取 Release 字体清单…".into());
            fetch_remote_font_manifest_with_route(env!("CARGO_PKG_VERSION"), route_mode)
        }
    };

    let remote = match remote {
        Ok(manifest) => {
            inner.lock_recover().manifest = Some(manifest.clone());
            manifest
        }
        Err(error) => {
            finish_task(
                inner,
                owner,
                0,
                format!("无法获取 Release 字体清单：{error}"),
                false,
                None,
            );
            return;
        }
    };

    let staging_root = std::env::temp_dir().join(format!(
        "glide-dock-font-stage-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let mut last_notified_pct = 5u8;
    let staged_result = download_and_extract_font_with_route(
        &remote,
        &entry,
        &staging_root,
        route_mode,
        |source, pct| {
            let mapped = 8 + (u16::from(pct) * 78 / 100) as u8;
            if mapped >= last_notified_pct.saturating_add(3) || pct == 100 {
                last_notified_pct = mapped;
                update_progress(
                    inner,
                    owner,
                    i32::from(mapped),
                    format!("正在从 {} 下载 {}（{pct}%）", source.label(), entry.name),
                );
            }
        },
    );

    let staged_dir = match staged_result {
        Ok(path) => path,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_root);
            finish_task(
                inner,
                owner,
                0,
                format!("下载 {} 失败：{error}", entry.name),
                false,
                None,
            );
            return;
        }
    };

    let target_root = target_fonts_root();
    let needs_uac = !is_elevated() && !fonts_dir_writable(&target_root);
    update_progress(
        inner,
        owner,
        92,
        if needs_uac {
            format!("正在请求 Windows UAC 管理员权限以安装 {}…", entry.name)
        } else {
            format!("正在安装字体 {}…", entry.name)
        },
    );

    let install_res = apply_with_optional_elevation(FontWorkerAction::Install {
        target_root,
        dir: entry.dir.clone(),
        staged_dir,
    });
    let _ = fs::remove_dir_all(&staging_root);

    match install_res {
        Ok(()) => finish_task(
            inner,
            owner,
            100,
            format!("字体包 {} 已安装就绪。", entry.name),
            true,
            None,
        ),
        Err(error) => finish_task(inner, owner, 0, error, false, None),
    }
}

fn handle_remove(entry: FontCatalogEntry, inner: &Arc<Mutex<FontManageInner>>, owner: isize) {
    let target_root = target_fonts_root();
    let needs_uac = !is_elevated() && !fonts_dir_writable(&target_root);
    update_progress(
        inner,
        owner,
        55,
        if needs_uac {
            format!("正在请求 Windows UAC 管理员权限以移除 {}…", entry.name)
        } else {
            format!("正在移除字体 {}…", entry.name)
        },
    );

    match apply_with_optional_elevation(FontWorkerAction::Remove {
        target_root,
        dir: entry.dir.clone(),
    }) {
        Ok(()) => finish_task(
            inner,
            owner,
            100,
            format!("已移除字体包 {}。", entry.name),
            true,
            Some(entry.id),
        ),
        Err(error) => finish_task(inner, owner, 0, error, false, None),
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
    catalog_dirty: bool,
    removed_id: Option<String>,
) {
    {
        let mut guard = inner.lock_recover();
        guard.view.busy = false;
        guard.view.active_id.clear();
        guard.view.progress = progress;
        guard.view.status = status;
        guard.view.requires_uac = FontManageService::check_requires_uac();
        if catalog_dirty {
            guard.catalog_dirty = true;
        }
        if removed_id.is_some() {
            guard.removed_id = removed_id;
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
