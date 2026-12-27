//! Shell integration: shortcut resolution, launching and Explorer reveal.

use std::path::Path;

use dock_core::models::{
    DockItem, ItemKind, LaunchType, canonical_shell_target, file_stem, infer_launch_type,
    is_packaged_target, is_shell_item_target,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetCurrentProcess, OpenProcessToken,
    PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_KEYUP, VK_LWIN, keybd_event};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    AO_NONE, IApplicationActivationManager, IShellItem, IShellLinkW, SEE_MASK_FLAG_NO_UI,
    SEE_MASK_NOASYNC, SHCreateItemFromIDList, SHELLEXECUTEINFOW, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOW, SW_SHOWNORMAL};
use windows::core::{GUID, Interface, PCWSTR};

use crate::window::wide;

/// `CLSID_ShellLink` — not exported by the `windows` crate.
const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
/// `CLSID_ApplicationActivationManager`.
const CLSID_APPLICATION_ACTIVATION_MANAGER: GUID =
    GUID::from_u128(0x45BA127D_10A8_46EA_8AB7_56EA9078943C);

/// A path resolved into dock entry fields.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedEntry {
    /// Entry kind.
    pub kind: ItemKind,
    /// How the entry should be started.
    pub launch_type: LaunchType,
    /// Display label.
    pub display_name: String,
    /// Resolved launch target. Falls back to the dropped path when resolution
    /// fails so the entry is never lost.
    pub target_path: String,
    /// Custom icon location (`path,index`) carried by the original shortcut.
    pub icon_location: Option<String>,
    /// Shortcut arguments.
    pub arguments: Option<String>,
    /// Shortcut working directory.
    pub working_directory: Option<String>,
}

impl ResolvedEntry {
    /// Converts the entry to a persistable dock item.
    #[must_use]
    pub fn into_item(self, id: u32) -> DockItem {
        DockItem {
            id,
            kind: self.kind,
            launch_type: self.launch_type,
            display_name: self.display_name,
            target_path: self.target_path,
            icon_location: self.icon_location,
            custom_icon: None,
            arguments: self.arguments,
            working_directory: self.working_directory,
        }
    }

    /// Creates a packaged-app entry from a scan result.
    #[must_use]
    pub fn packaged_app(name: impl Into<String>, aumid: impl Into<String>) -> Self {
        Self {
            kind: ItemKind::Application,
            launch_type: LaunchType::PackagedApp,
            display_name: name.into(),
            target_path: aumid.into(),
            icon_location: None,
            arguments: None,
            working_directory: None,
        }
    }

    /// Creates a shell namespace entry (This PC, Recycle Bin) from a scan result.
    #[must_use]
    pub fn system_item(name: impl Into<String>, parsing_name: impl Into<String>) -> Self {
        let target_path = canonical_shell_target(&parsing_name.into());
        let kind = classify(&target_path);
        Self {
            kind,
            launch_type: infer_launch_type(&target_path, kind),
            display_name: name.into(),
            target_path,
            icon_location: None,
            arguments: None,
            working_directory: None,
        }
    }
}

/// Resolves a dropped path into an entry. Never returns `None` for a non-empty
/// path: unresolvable shortcuts fall back to the shortcut itself.
#[must_use]
pub fn resolve(path: &str) -> ResolvedEntry {
    let path = path.trim().trim_matches('"').to_string();
    if path.is_empty() {
        return ResolvedEntry {
            kind: ItemKind::File,
            launch_type: LaunchType::File,
            display_name: "Unknown".to_string(),
            target_path: String::new(),
            icon_location: None,
            arguments: None,
            working_directory: None,
        };
    }

    let extension = extension(&path);
    let resolved = if extension == "lnk" {
        resolve_shortcut(&path)
    } else {
        None
    };

    if let Some(shortcut) = resolved {
        let raw_target = if shortcut.target.is_empty() {
            path.clone()
        } else {
            expand_environment(&shortcut.target)
        };
        let target = canonical_shell_target(&strip_apps_folder(&raw_target));
        let kind = if is_packaged_target(&target) {
            ItemKind::Application
        } else {
            classify(&target)
        };
        let launch_type = infer_launch_type(&target, kind);
        let display_name = shortcut
            .virtual_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| display_name(&path, true));
        return ResolvedEntry {
            kind,
            launch_type,
            display_name,
            target_path: target,
            icon_location: shortcut.icon_location,
            arguments: shortcut.arguments,
            working_directory: shortcut.working_directory,
        };
    }

    let target = canonical_shell_target(&strip_apps_folder(&path));
    let kind = if is_packaged_target(&target) {
        ItemKind::Application
    } else {
        classify(&target)
    };
    let launch_type = infer_launch_type(&target, kind);
    ResolvedEntry {
        kind,
        launch_type,
        display_name: display_name(&path, false),
        target_path: target,
        icon_location: None,
        arguments: None,
        working_directory: None,
    }
}

struct ShortcutTarget {
    target: String,
    arguments: Option<String>,
    working_directory: Option<String>,
    icon_location: Option<String>,
    virtual_name: Option<String>,
}

/// Owns an absolute PIDL allocated by the shell so every early return frees it
/// exactly once.
struct OwnedPidl(*mut ITEMIDLIST);

impl Drop for OwnedPidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0.cast::<std::ffi::c_void>().cast_const())) };
        }
    }
}

fn resolve_shortcut(path: &str) -> Option<ShortcutTarget> {
    unsafe {
        let link: IShellLinkW = match CoCreateInstance(
            &CLSID_SHELL_LINK,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(link) => link,
            Err(error) => {
                tracing::debug!(%error, path, "shortcut COM creation failed");
                return None;
            }
        };
        let persist: IPersistFile = match link.cast() {
            Ok(persist) => persist,
            Err(error) => {
                tracing::debug!(%error, path, "shortcut IPersistFile cast failed");
                return None;
            }
        };
        let wide_path = wide(path);
        if let Err(error) = persist.Load(PCWSTR::from_raw(wide_path.as_ptr()), STGM_READ) {
            tracing::debug!(%error, path, "shortcut load failed");
            return None;
        }

        let mut buffer = [0u16; 1024];
        let mut target = match link.GetPath(&mut buffer, std::ptr::null_mut(), 0) {
            Ok(()) => from_wide(&buffer),
            Err(error) => {
                tracing::debug!(%error, path, "shortcut GetPath failed");
                String::new()
            }
        };
        let mut buffer = [0u16; 1024];
        let arguments = match link.GetArguments(&mut buffer) {
            Ok(()) => {
                let text = from_wide(&buffer);
                (!text.is_empty()).then_some(text)
            }
            Err(error) => {
                tracing::debug!(%error, path, "shortcut GetArguments failed");
                None
            }
        };
        let mut buffer = [0u16; 1024];
        let working_directory = match link.GetWorkingDirectory(&mut buffer) {
            Ok(()) => {
                let text = from_wide(&buffer);
                (!text.is_empty()).then_some(text)
            }
            Err(error) => {
                tracing::debug!(%error, path, "shortcut GetWorkingDirectory failed");
                None
            }
        };

        let mut icon_buffer = [0u16; 1024];
        let mut icon_index = 0i32;
        let icon_location = match link.GetIconLocation(&mut icon_buffer, &mut icon_index) {
            Ok(()) => {
                let text = from_wide(&icon_buffer);
                let text = text.trim();
                (!text.is_empty()).then(|| format!("{},{}", expand_environment(text), icon_index))
            }
            Err(error) => {
                tracing::debug!(%error, path, "shortcut GetIconLocation failed");
                None
            }
        };

        // A shortcut to a shell namespace item (This PC, Recycle Bin) has no
        // filesystem path at all; its identity lives in the IDList. Resolving it
        // to a `shell:::{GUID}` parsing name keeps the entry portable.
        let mut virtual_name = None;
        if target.is_empty() {
            match link.GetIDList() {
                Ok(pidl) => {
                    let _guard = OwnedPidl(pidl);
                    if let Some((parsing, name)) = shell_item_names(pidl) {
                        target = parsing;
                        virtual_name = Some(name);
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, path, "shortcut GetIDList failed");
                }
            }
        }

        Some(ShortcutTarget {
            target,
            arguments,
            working_directory,
            icon_location,
            virtual_name,
        })
    }
}

/// Reads the canonical parsing name and localized label of a namespace PIDL.
/// Returns `None` when the target is not a `::{GUID}` namespace item.
fn shell_item_names(pidl: *const ITEMIDLIST) -> Option<(String, String)> {
    let item: IShellItem = unsafe { SHCreateItemFromIDList(pidl) }.ok()?;
    let parsing = item_display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING)?;
    if !parsing.trim().starts_with("::{") {
        return None;
    }
    let name = item_display_name(&item, SIGDN_NORMALDISPLAY)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| parsing.clone());
    Some((parsing, name))
}

fn item_display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    let text = unsafe { item.GetDisplayName(kind) }.ok()?;
    let result = unsafe { text.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(text.0.cast::<std::ffi::c_void>().cast_const())) };
    result
}

/// Launches an item with administrator elevation (`"runas"`).
pub fn launch_as_admin(item: &DockItem) -> std::result::Result<(), String> {
    let launch_type = item.infer_launch_type();
    let target = match launch_type {
        LaunchType::Exe | LaunchType::Shortcut | LaunchType::File | LaunchType::Auto => {
            let expanded = expand_environment(item.target_path.trim());
            if expanded.is_empty() {
                return Err("目标路径为空".to_string());
            }
            expanded
        }
        LaunchType::PackagedApp | LaunchType::Url | LaunchType::Folder | LaunchType::ShellItem => {
            return Err("该条目类型不支持管理员启动".to_string());
        }
    };
    if target.trim().is_empty() {
        return Err("目标路径为空".to_string());
    }
    let operation = wide("runas");
    let file = wide(&target);
    // A `.lnk` already carries its own arguments; passing them again duplicates them.
    let use_shortcut = launch_type == LaunchType::Shortcut && Path::new(&target).is_file();
    let arguments = wide(if use_shortcut {
        ""
    } else {
        item.arguments.as_deref().unwrap_or("")
    });
    let directory = launch_directory(item, use_shortcut);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: PCWSTR::from_raw(operation.as_ptr()),
        lpFile: PCWSTR::from_raw(file.as_ptr()),
        lpParameters: if arguments.len() > 1 {
            PCWSTR::from_raw(arguments.as_ptr())
        } else {
            PCWSTR::null()
        },
        lpDirectory: directory
            .as_deref()
            .map_or(PCWSTR::null(), |path| PCWSTR::from_raw(path.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|error| {
        if error.code().0 as u32 == 0x8007_04C7 {
            "已取消管理员权限授权".to_string()
        } else {
            format!("无法以管理员身份启动：{error}")
        }
    })
}

/// Launches an item through the appropriate native API. Returns a human
/// readable error.
pub fn launch(item: &DockItem) -> std::result::Result<(), String> {
    match item.infer_launch_type() {
        LaunchType::Exe => launch_exe(item),
        LaunchType::Shortcut => launch_shortcut(item),
        LaunchType::ShellItem => launch_shell_item(item),
        LaunchType::File | LaunchType::Folder | LaunchType::Url => launch_shell(item),
        LaunchType::PackagedApp => launch_packaged(item),
        LaunchType::Auto => launch_shell(item),
    }
}

fn launch_exe(item: &DockItem) -> std::result::Result<(), String> {
    let target = expand_environment(item.target_path.trim());
    if target.is_empty() || !is_executable(&target) {
        return launch_fallback(item);
    }
    let directory = launch_directory(item, false);
    match launch_executable(item, &target, directory.as_deref()) {
        Ok(()) => Ok(()),
        Err(error) => {
            tracing::warn!(%error, path = %target, "direct launch failed; falling back to shell");
            launch_fallback(item).map_err(|fallback| format!("{error}; {fallback}"))
        }
    }
}

fn launch_shortcut(item: &DockItem) -> std::result::Result<(), String> {
    let target = item.target_path.trim();
    if Path::new(target).is_file() {
        let operation = wide("open");
        let file = wide(target);
        return shell_execute(&operation, &file, &[], None);
    }
    launch_shell(item)
}

/// Opens a shell namespace item (This PC, Recycle Bin, Control Panel).
///
/// These have no filesystem path, so arguments and a working directory are
/// meaningless. `ShellExecuteExW` understands the `shell:::{GUID}` parsing name
/// directly; Explorer is the fallback for shells that reject it.
fn launch_shell_item(item: &DockItem) -> std::result::Result<(), String> {
    let target = item.target_path.trim();
    if target.is_empty() {
        return Err("目标路径为空".to_string());
    }
    let operation = wide("open");
    let file = wide(target);
    match shell_execute(&operation, &file, &[], None) {
        Ok(()) => Ok(()),
        Err(error) => {
            tracing::warn!(%error, %target, "shell item launch failed; falling back to explorer");
            open_in_explorer(target).map_err(|fallback| format!("{error}; {fallback}"))
        }
    }
}

fn launch_shell(item: &DockItem) -> std::result::Result<(), String> {
    let file_text = item.target_path.trim();
    if file_text.is_empty() {
        return Err("目标路径为空".to_string());
    }
    let operation = wide("open");
    let file = wide(file_text);
    let arguments = wide(item.arguments.as_deref().unwrap_or(""));
    let directory = launch_directory(item, false);
    shell_execute(&operation, &file, &arguments, directory.as_deref())
}

fn launch_fallback(item: &DockItem) -> std::result::Result<(), String> {
    launch_shell(item)
}

fn launch_packaged(item: &DockItem) -> std::result::Result<(), String> {
    let aumid = strip_apps_folder(item.target_path.trim());
    if aumid.is_empty() {
        return Err("商店应用缺少 AppUserModelID".to_string());
    }
    let manager: IApplicationActivationManager = match unsafe {
        CoCreateInstance(
            &CLSID_APPLICATION_ACTIVATION_MANAGER,
            None::<&windows::core::IUnknown>,
            CLSCTX_ALL,
        )
    } {
        Ok(manager) => manager,
        Err(error) => return launch_packaged_fallback(&aumid, &error.to_string()),
    };
    let aumid_wide = wide(&aumid);
    let arguments = wide(item.arguments.as_deref().unwrap_or(""));
    let activated = unsafe {
        manager.ActivateApplication(
            PCWSTR::from_raw(aumid_wide.as_ptr()),
            PCWSTR::from_raw(arguments.as_ptr()),
            AO_NONE,
        )
    };
    match activated {
        Ok(_pid) => Ok(()),
        Err(error) => launch_packaged_fallback(&aumid, &error.to_string()),
    }
}

/// Low-integrity processes (for example a debug build under a restricted
/// workspace) cannot activate `ApplicationActivationManager`. The shell's
/// virtual Apps folder still starts the same packaged app for them.
fn launch_packaged_fallback(
    aumid: &str,
    activation_error: &str,
) -> std::result::Result<(), String> {
    let operation = wide("open");
    let path = wide(&format!("shell:AppsFolder\\{aumid}"));
    shell_execute(&operation, &path, &[], None).map_err(|fallback| {
        format!("无法激活商店应用：{activation_error}；回退启动也失败：{fallback}")
    })
}

fn shell_execute(
    operation: &[u16],
    file: &[u16],
    arguments: &[u16],
    directory: Option<&[u16]>,
) -> std::result::Result<(), String> {
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR::from_raw(operation.as_ptr()),
        lpFile: PCWSTR::from_raw(file.as_ptr()),
        lpParameters: if arguments.len() > 1 {
            PCWSTR::from_raw(arguments.as_ptr())
        } else {
            PCWSTR::null()
        },
        lpDirectory: directory.map_or(PCWSTR::null(), |path| PCWSTR::from_raw(path.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    unsafe { ShellExecuteExW(&mut info) }.map_err(|error| format!("无法启动：{error}"))
}

fn is_executable(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
}

fn launch_executable(
    item: &DockItem,
    target: &str,
    directory: Option<&[u16]>,
) -> std::result::Result<(), String> {
    let application = wide(target);
    let mut command_line = format!("\"{target}\"");
    if let Some(arguments) = item.arguments.as_deref() {
        let arguments = arguments.trim();
        if !arguments.is_empty() {
            command_line.push(' ');
            command_line.push_str(arguments);
        }
    }
    let mut command_line: Vec<u16> = command_line.encode_utf16().chain([0]).collect();

    let mut token = HANDLE::default();
    let mut environment = std::ptr::null_mut();
    let has_environment = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut token,
        )
        .is_ok()
            && CreateEnvironmentBlock(&mut environment, Some(token), false).is_ok()
    };

    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: SW_SHOWNORMAL.0 as u16,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    let result = unsafe {
        CreateProcessW(
            PCWSTR::from_raw(application.as_ptr()),
            Some(windows::core::PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            has_environment.then_some(environment.cast()),
            directory.map_or(PCWSTR::null(), |path| PCWSTR::from_raw(path.as_ptr())),
            &startup,
            &mut process,
        )
    };

    if has_environment {
        unsafe {
            let _ = DestroyEnvironmentBlock(environment.cast_const());
        }
    }
    if !token.is_invalid() {
        unsafe {
            let _ = CloseHandle(token);
        }
    }

    match result {
        Ok(()) => {
            unsafe {
                let _ = CloseHandle(process.hThread);
                let _ = CloseHandle(process.hProcess);
            }
            Ok(())
        }
        Err(error) => Err(format!("无法启动：{error}")),
    }
}

/// Chooses a sane working directory so the child does not inherit the dock's
/// own install directory (which can contain unrelated DLLs) or an empty path.
fn launch_directory(item: &DockItem, use_shortcut: bool) -> Option<Vec<u16>> {
    if let Some(directory) = item.working_directory.as_deref() {
        let directory = directory.trim();
        if !directory.is_empty() && Path::new(directory).is_dir() {
            return Some(wide(directory));
        }
        if !directory.is_empty() {
            tracing::debug!(%directory, "shortcut working directory is missing; using target folder");
        }
    }

    if use_shortcut {
        return None;
    }

    let target = item.target_path.trim();
    let target_path = Path::new(target);
    if target_path.is_file()
        && let Some(parent) = target_path.parent().filter(|parent| parent.is_dir())
    {
        return Some(wide(&parent.to_string_lossy()));
    }
    None
}

/// Opens an item's location in Explorer. Files are selected, folders opened.
pub fn reveal(item: &DockItem) -> std::result::Result<(), String> {
    match item.infer_launch_type() {
        // Packaged apps have no stable file-system folder to select; open the
        // virtual Apps folder instead.
        LaunchType::PackagedApp => return open_path("shell:AppsFolder"),
        // A namespace item is its own location.
        LaunchType::ShellItem => return open_path(item.target_path.trim()),
        _ => {}
    }
    let path = item.target_path.trim();
    if path.is_empty() {
        return Err("目标路径为空".to_string());
    }
    let path_ref = Path::new(path);
    if path_ref.is_dir() {
        return open_path(path);
    }
    let parent = path_ref.parent().unwrap_or_else(|| Path::new(""));
    if !parent.exists() {
        return Err(format!("路径不存在: {}", parent.display()));
    }
    if path.contains('"') {
        return Err("路径包含非法字符".to_string());
    }
    // A trailing separator would escape the closing quote of `/select,"..."`.
    let select_path = path.trim_end_matches(['\\', '/']);
    open_in_explorer(&format!("/select,\"{select_path}\""))
}

/// Runs Explorer with `parameters`, resolving the executable from the system
/// directory so a planted copy in the process CWD/PATH cannot be launched
/// instead, and anchoring the child's CWD.
fn open_in_explorer(parameters: &str) -> std::result::Result<(), String> {
    let mut system_dir = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut system_dir)) } as usize;
    let (explorer, directory) = if len > 0 && len < system_dir.len() {
        let dir = String::from_utf16_lossy(&system_dir[..len]);
        (wide(&format!("{dir}\\explorer.exe")), Some(wide(&dir)))
    } else {
        (wide("explorer.exe"), None)
    };
    let operation = wide("open");
    let parameters = wide(parameters);
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR::from_raw(operation.as_ptr()),
            PCWSTR::from_raw(explorer.as_ptr()),
            PCWSTR::from_raw(parameters.as_ptr()),
            directory
                .as_ref()
                .map_or(PCWSTR::default(), |dir| PCWSTR::from_raw(dir.as_ptr())),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        Err(format!("打开文件位置失败，错误码 {code}"))
    } else {
        Ok(())
    }
}

/// Opens the Windows Start menu with the native Win key chord.
///
/// This is intentionally not routed through `cmd.exe` / PowerShell and does not
/// require the dock window to be active.
pub fn open_start_menu() -> std::result::Result<(), String> {
    unsafe {
        keybd_event(VK_LWIN.0 as u8, 0, Default::default(), 0);
        keybd_event(VK_LWIN.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
    Ok(())
}

/// Opens a folder in Explorer.
pub fn open_path(path: &str) -> std::result::Result<(), String> {
    if path.trim().is_empty() {
        return Err("路径为空".to_string());
    }
    let operation = wide("open");
    let target = wide(path);
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR::from_raw(operation.as_ptr()),
            PCWSTR::from_raw(target.as_ptr()),
            PCWSTR::default(),
            PCWSTR::default(),
            SW_SHOW,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        Err(format!("打开路径失败，错误码 {code}"))
    } else {
        Ok(())
    }
}

/// Whether filesystem metadata queries for `path` may stall on the network.
///
/// Uses only string inspection and `GetDriveTypeW`, which consults the mount
/// manager without contacting any server, so this is safe on the UI thread.
/// Unknown and disconnected drives are conservatively treated as remote.
#[must_use]
pub fn is_remote_path(path: &str) -> bool {
    let path = path.trim();
    // Win32 normalizes `/` to `\`, so `//server/share` and `//?/UNC/...` reach the
    // network too; inspect a normalized form (only allocate when needed).
    let normalized;
    let path = if path.contains('/') {
        normalized = path.replace('/', "\\");
        normalized.as_str()
    } else {
        path
    };
    if let Some(rest) = path.strip_prefix("\\\\") {
        if let Some(extended) = rest.strip_prefix("?\\") {
            if extended
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UNC\\"))
            {
                return true;
            }
            // `\\?\GLOBALROOT\...` bypasses Win32 path normalization and can name
            // remote devices; treat it conservatively as remote.
            if extended
                .get(..11)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("GLOBALROOT\\"))
            {
                return true;
            }
            return drive_is_remote(extended);
        }
        // UNC shares and \\.\ device paths.
        return true;
    }
    drive_is_remote(path)
}

fn drive_is_remote(path: &str) -> bool {
    // Win32 drive-type codes (GetDriveTypeW); the `windows` crate does not
    // export named constants for these.
    const DRIVE_UNKNOWN: u32 = 0;
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_REMOTE: u32 = 4;
    let bytes = path.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    let root = format!("{}:\\", bytes[0] as char);
    let wide_root = wide(&root);
    let drive_type = unsafe { GetDriveTypeW(PCWSTR::from_raw(wide_root.as_ptr())) };
    matches!(drive_type, DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR | DRIVE_REMOTE)
}

fn classify(path: &str) -> ItemKind {
    if is_shell_item_target(path) || Path::new(path).is_dir() {
        return ItemKind::Folder;
    }
    let extension = extension(path);
    if matches!(
        extension.as_str(),
        "exe" | "com" | "bat" | "cmd" | "msi" | "appref-ms" | "ahk"
    ) {
        ItemKind::Application
    } else {
        ItemKind::File
    }
}

fn display_name(path: &str, is_shortcut: bool) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let name = trimmed
        .rsplit(['\\', '/'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(trimmed);
    if name.is_empty() {
        return path.to_string();
    }
    if is_shortcut || !Path::new(path).is_dir() {
        let stem = file_stem(name);
        if !stem.is_empty() {
            return stem.to_string();
        }
    }
    name.to_string()
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Stores packaged entries as bare AUMIDs so activation and de-duplication do
/// not need to understand the `shell:AppsFolder\` prefix.
#[must_use]
fn strip_apps_folder(target: &str) -> String {
    let trimmed = target.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("shell:appsfolder\\") {
        return trimmed
            .get("shell:AppsFolder\\".len()..)
            .unwrap_or(trimmed)
            .to_string();
    }
    trimmed.to_string()
}

fn from_wide(buffer: &[u16]) -> String {
    let length = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// Expands `%VAR%` sequences using the process environment. Unknown variables
/// are left untouched.
#[must_use]
pub fn expand_environment(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                if name.is_empty() {
                    output.push('%');
                } else if let Ok(value) = std::env::var(name) {
                    output.push_str(&value);
                } else {
                    output.push('%');
                    output.push_str(name);
                    output.push('%');
                }
                rest = &after[end + 1..];
            }
            None => {
                output.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::ComGuard;

    #[test]
    fn remote_path_detection() {
        assert!(is_remote_path("\\\\server\\share\\app.exe"));
        assert!(is_remote_path("\\\\?\\UNC\\server\\share\\app.exe"));
        assert!(is_remote_path("  \\\\server\\share  "));
        assert!(is_remote_path("//server/share/app.exe"));
        assert!(is_remote_path("\\\\?\\GLOBALROOT\\Device\\Mup\\share"));
        assert!(!is_remote_path("C:\\Windows\\notepad.exe"));
        assert!(!is_remote_path("shell:AppsFolder\\SomeApp"));
        assert!(!is_remote_path("relative\\path.exe"));
        assert!(!is_remote_path("https://example.com/app.exe"));
        assert!(!is_remote_path(""));
    }

    #[test]
    fn environment_expansion_keeps_unknown_variables() {
        let value = expand_environment("%GLIDE_DOCK_DOES_NOT_EXIST%\\file.exe");
        assert_eq!(value, "%GLIDE_DOCK_DOES_NOT_EXIST%\\file.exe");
    }

    #[test]
    fn environment_expansion_uses_known_variables() {
        // `windir` is present on every Windows installation.
        if let Ok(windir) = std::env::var("windir") {
            let value = expand_environment("%windir%\\notepad.exe");
            assert_eq!(value, format!("{windir}\\notepad.exe"));
        }
    }

    #[test]
    fn resolve_plain_exe_keeps_application_kind() {
        let entry = resolve("C:\\Windows\\notepad.exe");
        assert_eq!(entry.kind, ItemKind::Application);
        assert_eq!(entry.launch_type, LaunchType::Exe);
        assert!(entry.icon_location.is_none());
        assert_eq!(entry.target_path, "C:\\Windows\\notepad.exe");
        assert_eq!(entry.display_name, "notepad");
    }

    #[test]
    fn resolve_missing_path_keeps_entry() {
        let entry = resolve("C:\\does\\not\\exist\\thing.exe");
        assert_eq!(entry.kind, ItemKind::Application);
        assert_eq!(entry.launch_type, LaunchType::Exe);
        assert_eq!(entry.target_path, "C:\\does\\not\\exist\\thing.exe");
        assert_eq!(entry.display_name, "thing");
    }

    #[test]
    fn resolve_folder_keeps_name() {
        let entry = resolve("C:\\Windows");
        assert_eq!(entry.kind, ItemKind::Folder);
        assert_eq!(entry.launch_type, LaunchType::Folder);
        assert_eq!(entry.display_name, "Windows");
    }

    #[test]
    fn resolved_lnk_uses_direct_exe_launch() {
        let _com = ComGuard::sta();
        let test_dir = crate::test_data_dir();
        let path = test_dir.join(format!("glide-dock-launch-type-{}.lnk", std::process::id()));
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&CLSID_SHELL_LINK, None, CLSCTX_INPROC_SERVER) }
                .expect("shell link");
        let target = wide("C:\\Windows\\System32\\notepad.exe");
        let arguments = wide("--glide-dock-test");
        let directory = wide("C:\\Windows\\System32");
        let path_wide = wide(path.to_string_lossy().as_ref());
        unsafe {
            link.SetPath(PCWSTR::from_raw(target.as_ptr()))
                .expect("target");
            link.SetArguments(PCWSTR::from_raw(arguments.as_ptr()))
                .expect("arguments");
            link.SetWorkingDirectory(PCWSTR::from_raw(directory.as_ptr()))
                .expect("directory");
            let file: IPersistFile = link.cast().expect("IPersistFile");
            file.Save(PCWSTR::from_raw(path_wide.as_ptr()), true)
                .expect("save shortcut");
        }
        let entry = resolve(path.to_string_lossy().as_ref());
        let _ = std::fs::remove_file(&path);
        assert_eq!(entry.launch_type, LaunchType::Exe);
        assert_eq!(entry.kind, ItemKind::Application);
        assert_eq!(entry.target_path, "C:\\Windows\\System32\\notepad.exe");
        assert_eq!(entry.arguments.as_deref(), Some("--glide-dock-test"));
        assert_eq!(
            entry.working_directory.as_deref(),
            Some("C:\\Windows\\System32")
        );
    }

    #[test]
    fn resolved_lnk_captures_custom_icon_location() {
        let _com = ComGuard::sta();
        let test_dir = crate::test_data_dir();
        let path = test_dir.join(format!("glide-dock-icon-{}.lnk", std::process::id()));
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&CLSID_SHELL_LINK, None, CLSCTX_INPROC_SERVER) }
                .expect("shell link");
        let target = wide("C:\\Windows\\System32\\notepad.exe");
        let icon = wide("C:\\Windows\\System32\\shell32.dll");
        let path_wide = wide(path.to_string_lossy().as_ref());
        unsafe {
            link.SetPath(PCWSTR::from_raw(target.as_ptr()))
                .expect("target");
            link.SetIconLocation(PCWSTR::from_raw(icon.as_ptr()), -21764)
                .expect("icon location");
            let file: IPersistFile = link.cast().expect("IPersistFile");
            file.Save(PCWSTR::from_raw(path_wide.as_ptr()), true)
                .expect("save shortcut");
        }
        let entry = resolve(path.to_string_lossy().as_ref());
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            entry.icon_location.as_deref(),
            Some("C:\\Windows\\System32\\shell32.dll,-21764"),
            "a negative resource index must survive verbatim"
        );
    }

    #[test]
    fn resolved_virtual_lnk_yields_shell_item() {
        use windows::Win32::UI::Shell::{
            FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, SHGetIDListFromObject, SHGetKnownFolderItem,
        };

        let _com = ComGuard::sta();
        let folder: IShellItem =
            unsafe { SHGetKnownFolderItem(&FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, None) }
                .expect("This PC known folder");
        let pidl = unsafe { SHGetIDListFromObject(&folder) }.expect("This PC IDList");
        let test_dir = crate::test_data_dir();
        let path = test_dir.join(format!("glide-dock-virtual-{}.lnk", std::process::id()));
        let path_wide = wide(path.to_string_lossy().as_ref());
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&CLSID_SHELL_LINK, None, CLSCTX_INPROC_SERVER) }
                .expect("shell link");
        unsafe {
            link.SetIDList(pidl).expect("SetIDList");
            let file: IPersistFile = link.cast().expect("IPersistFile");
            file.Save(PCWSTR::from_raw(path_wide.as_ptr()), true)
                .expect("save shortcut");
            CoTaskMemFree(Some(pidl.cast::<std::ffi::c_void>().cast_const()));
        }
        let entry = resolve(path.to_string_lossy().as_ref());
        let _ = std::fs::remove_file(&path);
        assert_eq!(entry.launch_type, LaunchType::ShellItem);
        assert_eq!(entry.kind, ItemKind::Folder);
        assert!(
            entry.target_path.starts_with("shell:::{"),
            "unexpected target: {}",
            entry.target_path
        );
        assert!(
            !entry.display_name.trim().is_empty(),
            "the localized namespace name must be captured"
        );
        assert_ne!(
            entry.target_path,
            path.to_string_lossy(),
            "must not fall back to the .lnk itself"
        );
    }

    #[test]
    fn packaged_aumid_is_recognized() {
        let entry = resolve("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        assert_eq!(entry.kind, ItemKind::Application);
        assert_eq!(entry.launch_type, LaunchType::PackagedApp);
        assert_eq!(
            entry.target_path,
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        );
    }

    #[test]
    fn activation_manager_can_be_created() {
        let _com = ComGuard::sta();
        if crate::system::is_low_integrity() {
            // AAM denies low-integrity callers; `launch_packaged` falls back to
            // shell activation in that case.
            return;
        }
        let manager: IApplicationActivationManager = unsafe {
            CoCreateInstance(
                &CLSID_APPLICATION_ACTIVATION_MANAGER,
                None::<&windows::core::IUnknown>,
                CLSCTX_ALL,
            )
        }
        .expect("ApplicationActivationManager");
        drop(manager);
    }
}
