//! Start Menu / Desktop shortcut management and Known Folder lookups.

use std::fs;
use std::io;
#[cfg(not(glide_uninstaller))]
use std::path::Path;
use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
#[cfg(not(glide_uninstaller))]
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::UI::Shell::SHGetKnownFolderPath;
#[cfg(glide_uninstaller)]
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
};
#[cfg(not(glide_uninstaller))]
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
    IShellLinkW,
};
use windows::core::GUID;
#[cfg(not(glide_uninstaller))]
use windows::core::{Interface, PCWSTR};

#[cfg(not(glide_uninstaller))]
use super::wide_os;
use super::{InstallScope, PRODUCT};

#[cfg(not(glide_uninstaller))]
pub(super) fn create_shortcuts(
    directory: &Path,
    scope: InstallScope,
    desktop: bool,
) -> io::Result<()> {
    let programs_id = if scope == InstallScope::AllUsers {
        &FOLDERID_CommonPrograms
    } else {
        &FOLDERID_Programs
    };
    let menu = known_folder(programs_id)?.join(PRODUCT);
    fs::create_dir_all(&menu)?;
    let dock = directory.join("glide-dock.exe");
    let icon = directory.join("assets/brand/03-Windows-ICO/Glide-Dock-FullColor.ico");
    create_shortcut(&dock, &icon, &menu.join("Glide-Dock.lnk"))?;
    if desktop {
        let folder = if scope == InstallScope::AllUsers {
            &FOLDERID_PublicDesktop
        } else {
            &FOLDERID_Desktop
        };
        create_shortcut(&dock, &icon, &known_folder(folder)?.join("Glide-Dock.lnk"))?;
    }
    Ok(())
}

pub(super) fn remove_shortcuts(scope: InstallScope) -> io::Result<()> {
    let mut errors = Vec::new();
    let folders = match scope {
        InstallScope::CurrentUser => [&FOLDERID_Programs, &FOLDERID_Desktop],
        InstallScope::AllUsers => [&FOLDERID_CommonPrograms, &FOLDERID_PublicDesktop],
    };
    for (index, folder) in folders.into_iter().enumerate() {
        let base = match known_folder(folder) {
            Ok(path) => path,
            Err(error) => {
                errors.push(error.to_string());
                continue;
            }
        };
        let group = if index == 0 { base.join(PRODUCT) } else { base };
        for name in ["Glide-Dock.lnk", "Glide-Dock 设置.lnk"] {
            let path = group.join(name);
            if let Err(error) = fs::remove_file(&path)
                && error.kind() != io::ErrorKind::NotFound
            {
                errors.push(format!("{}：{error}", path.display()));
            }
        }
        if index == 0 && fs::read_dir(&group).is_ok_and(|mut entries| entries.next().is_none()) {
            let _ = fs::remove_dir(group);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("；")))
    }
}

#[cfg(not(glide_uninstaller))]
fn create_shortcut(executable: &Path, icon: &Path, destination: &Path) -> io::Result<()> {
    let _com = dock_platform_windows::ComGuard::sta();
    let clsid = GUID::from_u128(0x0002_1401_0000_0000_c000_0000_0000_0046);
    let shell: IShellLinkW = unsafe { CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER) }
        .map_err(io::Error::other)?;
    let executable = wide_os(executable.as_os_str());
    let icon = wide_os(icon.as_os_str());
    let working = wide_os(executable_path(executable.as_slice()).as_os_str());
    unsafe {
        shell
            .SetPath(PCWSTR(executable.as_ptr()))
            .map_err(io::Error::other)?;
        shell
            .SetWorkingDirectory(PCWSTR(working.as_ptr()))
            .map_err(io::Error::other)?;
        shell
            .SetDescription(PCWSTR(dock_platform_windows::wide("Glide-Dock").as_ptr()))
            .map_err(io::Error::other)?;
        shell
            .SetIconLocation(PCWSTR(icon.as_ptr()), 0)
            .map_err(io::Error::other)?;
        let persist: IPersistFile = shell.cast().map_err(io::Error::other)?;
        persist
            .Save(PCWSTR(wide_os(destination.as_os_str()).as_ptr()), true)
            .map_err(io::Error::other)?;
    }
    Ok(())
}

#[cfg(not(glide_uninstaller))]
fn executable_path(path: &[u16]) -> PathBuf {
    let path = String::from_utf16_lossy(path);
    Path::new(path.trim_end_matches('\0'))
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

pub(super) fn known_folder(id: &GUID) -> io::Result<PathBuf> {
    #[cfg(all(test, not(glide_uninstaller)))]
    if let Some(path) = super::flow_tests::folder_override(id) {
        return Ok(path);
    }
    let path =
        unsafe { SHGetKnownFolderPath(id, windows::Win32::UI::Shell::KNOWN_FOLDER_FLAG(0), None) }
            .map_err(io::Error::other)?;
    let owned = PathBuf::from(unsafe { path.to_string() }.map_err(io::Error::other)?);
    unsafe {
        CoTaskMemFree(Some(path.0.cast()));
    }
    Ok(owned)
}
