//! Built-in shell namespace items (This PC, Recycle Bin, Control Panel, Network).
//!
//! These folders have no filesystem path. Their identity is a shell parsing name
//! (`shell:::{GUID}`), a machine-independent constant, so a persisted entry stays
//! launchable on any Windows installation and survives a config export.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use dock_core::models::canonical_shell_target;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_ComputerFolder, FOLDERID_ControlPanelFolder, FOLDERID_NetworkFolder,
    FOLDERID_RecycleBinFolder, IShellItem, KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, MF_DISABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    PostMessageW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TPM_WORKAREA, TrackPopupMenuEx,
    WM_APP,
};
use windows::core::{GUID, PCWSTR};

use crate::com::ComGuard;
use crate::window::wide;

/// Posted to the dock window with a completed system item scan.
pub const WM_APP_SYSTEM_ITEMS: u32 = WM_APP + 13;

/// A shell namespace folder offered by the "add system item" menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemItem {
    /// Localized display name reported by the shell.
    pub display_name: String,
    /// Canonical launch target: `shell:::{GUID}`, or a real path when the known
    /// folder happens to be filesystem backed.
    pub parsing_name: String,
}

/// Background system item scanner.
pub struct SystemItemService {
    sender: Sender<()>,
    receiver: Receiver<Vec<SystemItem>>,
}

impl SystemItemService {
    /// Spawns the scanner worker. `hwnd` is only used to wake the UI thread.
    #[must_use]
    pub fn spawn(hwnd: HWND) -> Self {
        let (request_sender, request_receiver) = mpsc::channel::<()>();
        let (result_sender, result_receiver) = mpsc::channel::<Vec<SystemItem>>();
        let hwnd_value = hwnd.0 as isize;
        let spawn_result = thread::Builder::new()
            .name("glide-dock-system-items".to_string())
            .spawn(move || {
                let mut com: Option<ComGuard> = None;
                while request_receiver.recv().is_ok() {
                    let _ = com.get_or_insert_with(ComGuard::sta);
                    let items = known_system_items();
                    let _ = result_sender.send(items);
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_value as *mut _)),
                            WM_APP_SYSTEM_ITEMS,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
        if let Err(error) = spawn_result {
            tracing::error!(%error, "failed to spawn system item scanner");
        }
        Self {
            sender: request_sender,
            receiver: result_receiver,
        }
    }

    /// Queues a scan. Results arrive through [`WM_APP_SYSTEM_ITEMS`].
    pub fn request(&self) {
        let _ = self.sender.send(());
    }

    /// Drains completed scans.
    #[must_use]
    pub fn drain(&self) -> Vec<Vec<SystemItem>> {
        self.receiver.try_iter().collect()
    }
}

/// Resolves the built-in namespace folders. Requires an initialized STA.
///
/// Known Folder IDs are *not* the namespace CLSIDs (`FOLDERID_ComputerFolder`
/// differs from This PC's `{20D04FE0-…}`), so the canonical parsing name is read
/// back from the shell rather than hardcoded.
#[must_use]
pub fn known_system_items() -> Vec<SystemItem> {
    const FOLDERS: [GUID; 4] = [
        FOLDERID_ComputerFolder,
        FOLDERID_RecycleBinFolder,
        FOLDERID_ControlPanelFolder,
        FOLDERID_NetworkFolder,
    ];
    let mut items = Vec::new();
    for folder in FOLDERS {
        let Ok(item) =
            (unsafe { SHGetKnownFolderItem::<IShellItem>(&folder, KF_FLAG_DEFAULT, None) })
        else {
            continue;
        };
        let Some(parsing) = display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING) else {
            continue;
        };
        let parsing = canonical_shell_target(&parsing);
        if parsing.trim().is_empty() {
            continue;
        }
        let display_name = display_name(&item, SIGDN_NORMALDISPLAY)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| parsing.clone());
        items.push(SystemItem {
            display_name,
            parsing_name: parsing,
        });
    }
    items
}

/// Shows a native popup menu listing the system items. Returns the selected
/// index, or `None` when the menu was dismissed.
#[must_use]
pub fn pick_system_item(hwnd: HWND, items: &[SystemItem], at: POINT) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    let header = wide("选择要添加的系统项");
    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED | MF_DISABLED,
            0,
            PCWSTR::from_raw(header.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        for (index, item) in items.iter().enumerate() {
            let label = item.display_name.replace('&', "&&");
            let label = wide(&label);
            let _ = AppendMenuW(menu, MF_STRING, index + 1, PCWSTR::from_raw(label.as_ptr()));
        }
    }
    let selected = unsafe {
        TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_WORKAREA).0,
            at.x,
            at.y,
            hwnd,
            None,
        )
    };
    unsafe {
        let _ = DestroyMenu(menu);
    }
    let command = selected.0 as usize;
    if command == 0 {
        None
    } else {
        command.checked_sub(1).filter(|index| *index < items.len())
    }
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    let text = unsafe { item.GetDisplayName(kind) }.ok()?;
    let result = unsafe { text.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(text.0.cast::<std::ffi::c_void>().cast_const()));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_system_items_resolve_to_launchable_targets() {
        let _com = ComGuard::sta();
        let items = known_system_items();
        assert_eq!(
            items.len(),
            4,
            "This PC / Recycle Bin / Control Panel / Network"
        );
        for item in &items {
            assert!(!item.display_name.trim().is_empty());
            assert!(
                item.parsing_name.starts_with("shell:::{"),
                "unexpected parsing name: {}",
                item.parsing_name
            );
        }
        let unique: std::collections::BTreeSet<_> =
            items.iter().map(|item| &item.parsing_name).collect();
        assert_eq!(unique.len(), 4, "each folder must be distinct");
    }
}
