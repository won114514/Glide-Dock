//! Microsoft Store / MSIX app discovery for the Dock picker.
//!
//! Discovery walks the shell's virtual `AppsFolder`. Every Start-menu app is
//! exposed there; packaged apps carry an AppUserModelID (`Family!AppId`) that
//! can be activated with `IApplicationActivationManager`.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::thread;

use dock_core::models::is_packaged_target;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_SFObject, FOLDERID_AppsFolder, IEnumIDList, IShellFolder, IShellItem, KF_FLAG_DEFAULT,
    SHCONTF_FOLDERS, SHCONTF_NONFOLDERS, SHCreateItemWithParent, SHGetKnownFolderItem, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::com::ComGuard;

/// Posted to the dock window with a completed store scan.
pub const WM_APP_STORE_APPS: u32 = WM_APP + 5;

/// A packaged app exposed through its AppUserModelID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreApp {
    /// AppUserModelID used by `IApplicationActivationManager`.
    pub aumid: String,
    /// Localized display name from the shell Apps folder.
    pub display_name: String,
}

/// Background Store-app scanner.
pub type StoreAppService = PickerScanner<StoreApp>;

impl StoreAppService {
    /// Spawns the scanner worker. `hwnd` is only used to wake the UI thread.
    #[must_use]
    pub fn spawn(hwnd: HWND) -> Self {
        Self::new(hwnd, WM_APP_STORE_APPS, "glide-dock-store-apps", || {
            scan_store_apps().unwrap_or_else(|error| {
                tracing::warn!(%error, "store app scan failed");
                Vec::new()
            })
        })
    }
}

/// A menu may disappear or be replaced while shell enumeration is still
/// blocked in COM. Only the latest subscription can post a usable result.
pub struct PickerScanner<T> {
    sender: Sender<u64>,
    receiver: Receiver<(u64, Vec<T>)>,
    generation: Arc<AtomicU64>,
}

impl<T: Send + 'static> PickerScanner<T> {
    pub(crate) fn new(hwnd: HWND, message: u32, name: &str, scan: fn() -> Vec<T>) -> Self {
        let (sender, requests) = mpsc::channel();
        let (results, receiver) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let current = Arc::clone(&generation);
        let hwnd_value = hwnd.0 as isize;
        let spawn = thread::Builder::new().name(name.to_owned()).spawn(move || {
            let _com = ComGuard::sta();
            while let Ok(ticket) = requests.recv() {
                if ticket != current.load(Ordering::Acquire) {
                    continue;
                }
                let entries = scan();
                if ticket != current.load(Ordering::Acquire) {
                    continue;
                }
                if results.send((ticket, entries)).is_err() {
                    break;
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_value as *mut _)),
                        message,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });
        if let Err(error) = spawn {
            tracing::error!(%error, %name, "failed to spawn picker scanner");
        }
        Self {
            sender,
            receiver,
            generation,
        }
    }

    /// Queues a new scan, reporting whether the worker accepted the request.
    #[must_use]
    pub fn request(&self) -> bool {
        let ticket = self
            .generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        self.sender.send(ticket).is_ok()
    }

    /// Forget an in-flight result without blocking the UI on a shell call.
    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        for _ in self.receiver.try_iter() {}
    }

    /// Reject a late result even if its wakeup was already in the UI queue.
    #[must_use]
    pub fn drain(&self) -> Vec<Vec<T>> {
        let current = self.generation.load(Ordering::Acquire);
        self.receiver
            .try_iter()
            .filter_map(|(ticket, entries)| (ticket == current).then_some(entries))
            .collect()
    }
}

impl<T> Drop for PickerScanner<T> {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod scanner_tests {
    use super::*;

    #[test]
    fn a_cancelled_picker_cannot_deliver_to_a_reopened_menu() {
        let (sender, requests) = mpsc::channel();
        let (results, receiver) = mpsc::channel();
        let worker = PickerScanner {
            sender,
            receiver,
            generation: Arc::new(AtomicU64::new(0)),
        };
        assert!(worker.request());
        let first = requests.recv().unwrap();
        worker.cancel();
        assert!(worker.request());
        let second = requests.recv().unwrap();
        results.send((first, vec![1])).unwrap();
        assert!(worker.drain().is_empty());
        results.send((second, vec![2])).unwrap();
        assert_eq!(worker.drain(), vec![vec![2]]);
        drop(requests);
        assert!(!worker.request());
    }
}

/// Enumerates packaged apps visible in the Start menu's Apps folder.
pub fn scan_store_apps() -> std::result::Result<Vec<StoreApp>, String> {
    let folder_item: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) }
            .map_err(|error| format!("AppsFolder: {error}"))?;
    let folder: IShellFolder = unsafe {
        folder_item
            .BindToHandler(None::<&IBindCtx>, &BHID_SFObject)
            .map_err(|error| format!("AppsFolder shell folder: {error}"))
    }?;

    let mut enumerator: Option<IEnumIDList> = None;
    unsafe {
        folder
            .EnumObjects(
                HWND::default(),
                (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0) as u32,
                &mut enumerator,
            )
            .ok()
            .map_err(|error| format!("EnumObjects: {error}"))?;
    }
    let Some(enumerator) = enumerator else {
        return Ok(Vec::new());
    };

    let mut apps = Vec::new();
    let mut seen = BTreeSet::new();
    loop {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        let mut fetched = 0u32;
        let result =
            unsafe { enumerator.Next(std::slice::from_mut(&mut pidl), Some(&mut fetched)) };
        if result.is_err() || fetched == 0 || pidl.is_null() {
            break;
        }
        if let Ok(item) =
            unsafe { SHCreateItemWithParent::<&IShellFolder, IShellItem>(None, &folder, pidl) }
        {
            collect_item(&item, &mut apps, &mut seen);
        }
        unsafe {
            CoTaskMemFree(Some(pidl.cast::<c_void>().cast_const()));
        }
    }

    apps.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then_with(|| a.aumid.cmp(&b.aumid))
    });
    Ok(apps)
}

fn collect_item(item: &IShellItem, apps: &mut Vec<StoreApp>, seen: &mut BTreeSet<String>) {
    let Some(parsing_name) = display_name(item, SIGDN_DESKTOPABSOLUTEPARSING) else {
        return;
    };
    let aumid = parsing_name
        .strip_prefix("shell:AppsFolder\\")
        .or_else(|| parsing_name.strip_prefix("shell:appsfolder\\"))
        .unwrap_or(parsing_name.as_str())
        .to_string();
    if !is_packaged_target(&aumid) || !seen.insert(aumid.to_ascii_lowercase()) {
        return;
    }
    let display_name = display_name(item, SIGDN_NORMALDISPLAY)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| aumid.clone());
    apps.push(StoreApp {
        aumid,
        display_name,
    });
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    let text = unsafe { item.GetDisplayName(kind) }.ok()?;
    let result = unsafe { text.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(text.0.cast::<c_void>().cast_const()));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_store_apps_smoke() {
        let _com = ComGuard::sta();
        let apps = scan_store_apps().expect("store app scan");
        eprintln!("store apps: {}", apps.len());
        for app in apps.iter().take(5) {
            eprintln!("  {} -> {}", app.display_name, app.aumid);
        }
    }
}
