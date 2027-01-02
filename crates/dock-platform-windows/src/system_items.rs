//! Built-in shell namespace items (This PC, Recycle Bin, Control Panel, Network).
//!
//! These folders have no filesystem path. Their identity is a shell parsing name
//! (`shell:::{GUID}`), a machine-independent constant, so a persisted entry stays
//! launchable on any Windows installation and survives a config export.

use dock_core::models::canonical_shell_target;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_ComputerFolder, FOLDERID_ControlPanelFolder, FOLDERID_NetworkFolder,
    FOLDERID_RecycleBinFolder, IShellItem, KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;
use windows::core::GUID;

use crate::store::PickerScanner;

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
pub type SystemItemService = PickerScanner<SystemItem>;

impl SystemItemService {
    /// Spawns the scanner worker. `hwnd` is only used to wake the UI thread.
    #[must_use]
    pub fn spawn(hwnd: HWND) -> Self {
        Self::new(
            hwnd,
            WM_APP_SYSTEM_ITEMS,
            "glide-dock-system-items",
            known_system_items,
        )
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
    use crate::com::ComGuard;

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
