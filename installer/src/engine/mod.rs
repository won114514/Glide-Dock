//! Setup, upgrade, and uninstall operations, independent of the Tauri window.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Cursor};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_ProgramFiles};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW, WM_CLOSE};
use windows::core::PWSTR;
use zip::ZipArchive;

mod apps;
mod install;
mod registry;
mod shortcuts;
mod uninstall;
mod validation;

#[cfg(all(test, not(glide_uninstaller)))]
#[path = "../flow_tests.rs"]
mod flow_tests;

pub use apps::{create_first_run_config, scan_installed_apps};
pub use install::{install, install_selected_fonts};
pub use registry::find_install;
pub use uninstall::{remove_user_data, uninstall};
pub use validation::{resolve_install_target, validate_capacity, verify_uninstall_target};

use self::embedded_payload::{EMBEDDED_PAYLOAD, EMBEDDED_UNINSTALLER};
use shortcuts::known_folder;
use validation::{
    equal_path, existing_ancestor, invalid_directory, is_at_or_below, local_path, payload_path,
    safe_component,
};

pub(super) const PRODUCT: &str = "Glide-Dock";
pub(super) const UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide-Dock";
pub(super) const LEGACY_UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{9C6F1D7A-4B23-4D8E-9C1A-6E2F0A7B3C51}_is1";
pub const UNINSTALL_EXE: &str = "Glide-Dock 卸载程序.exe";
pub(super) const MINIMUM_FREE_SPACE: u64 = 256 * 1024 * 1024;

mod embedded_payload {
    include!(concat!(env!("OUT_DIR"), "/embedded_payload.rs"));
}

fn payload_bytes() -> &'static [u8] {
    #[cfg(all(test, not(glide_uninstaller)))]
    if flow_tests::sandbox_active() {
        return flow_tests::payload();
    }
    EMBEDDED_PAYLOAD
}

fn uninstaller_bytes() -> &'static [u8] {
    #[cfg(all(test, not(glide_uninstaller)))]
    if flow_tests::sandbox_active() {
        return b"MZ-uninstaller-fixture";
    }
    EMBEDDED_UNINSTALLER
}

/// File/registry scope for an installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallScope {
    /// Install for the account that launched Setup.
    CurrentUser,
    /// Install files and uninstall registration for the whole computer.
    AllUsers,
}

impl InstallScope {
    pub fn id(self) -> &'static str {
        match self {
            Self::CurrentUser => "current-user",
            Self::AllUsers => "all-users",
        }
    }
}

/// Choices made in the installation wizard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallOptions {
    pub scope: InstallScope,
    pub install_directory: PathBuf,
    pub create_desktop_shortcut: bool,
    pub enable_startup: bool,
    pub startup_mode: dock_platform_windows::startup::StartupMode,
    #[serde(default)]
    pub launch_after_install: bool,
    pub theme: dock_core::theme::ThemeMode,
    pub selected_apps: Vec<RecommendedApp>,
    #[serde(default)]
    pub selected_fonts: Vec<String>,
    pub update: bool,
}

/// An optional, already installed application that can be added to the Dock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecommendedApp {
    pub name: String,
    pub path: PathBuf,
    pub source: String,
}

/// Registry and file-system metadata for a discovered installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub scope: InstallScope,
    #[serde(default)]
    pub version: Option<String>,
    pub install_directory: PathBuf,
}

/// A user-visible installation progress update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallProgress {
    pub percent: u8,
    pub message: String,
}

/// Environment preflight result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreflightCheck {
    pub name: &'static str,
    pub message: String,
    pub passed: bool,
}

/// The embedded archive's size and contents summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadInfo {
    pub files: usize,
    pub uncompressed_bytes: u64,
}

/// Suggested installation location for the selected scope.
pub fn default_install_directory(scope: InstallScope) -> io::Result<PathBuf> {
    let base = match scope {
        InstallScope::CurrentUser => known_folder(&FOLDERID_LocalAppData)?.join("Programs"),
        InstallScope::AllUsers => known_folder(&FOLDERID_ProgramFiles)?,
    };
    Ok(base.join(PRODUCT))
}

/// Reads the embedded payload index without extracting any files.
pub fn installer_ready() -> bool {
    !super::UNINSTALL_ONLY && !uninstaller_bytes().is_empty() && inspect_payload().is_ok()
}

pub fn update_eligibility(record: &InstallRecord) -> super::version::UpdateEligibility {
    super::version::check(record.version.as_deref(), env!("CARGO_PKG_VERSION"))
}

pub fn ensure_update_allowed(options: &InstallOptions) -> io::Result<()> {
    if super::UNINSTALL_ONLY {
        return Err(io::Error::other("卸载程序不支持安装或更新。"));
    }
    let current = find_install();
    if !options.update {
        if current.is_some() {
            return Err(io::Error::other("安装记录已变更，请重新打开新版安装程序。"));
        }
        return Ok(());
    }
    let record = current.ok_or_else(|| io::Error::other("安装记录已变更，请重新打开安装程序。"))?;
    if record.scope != options.scope
        || !equal_path(&record.install_directory, &options.install_directory)
    {
        return Err(io::Error::other("更新位置已改变，请重新打开安装程序。"));
    }
    let eligibility = update_eligibility(&record);
    if !eligibility.allowed {
        return Err(io::Error::other(eligibility.message));
    }
    Ok(())
}

pub fn inspect_payload() -> zip::result::ZipResult<PayloadInfo> {
    let mut archive = ZipArchive::new(Cursor::new(payload_bytes()))?;
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut has_dock = false;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let path = payload_path(&entry)?;
        if path.components().count() == 1
            && path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("glide-dock.exe"))
        {
            has_dock = true;
        }
        files += 1;
        bytes = bytes
            .checked_add(entry.size())
            .ok_or(zip::result::ZipError::InvalidArchive(
                "payload size overflow",
            ))?;
    }
    if !has_dock {
        return Err(zip::result::ZipError::InvalidArchive(
            "Glide-Dock executable is missing",
        ));
    }
    Ok(PayloadInfo {
        files,
        uncompressed_bytes: bytes,
    })
}

fn platform_supported() -> bool {
    std::env::consts::ARCH == "x86_64" && dock_platform_windows::windows_build() >= 17_763
}

/// Checks basic platform and payload requirements for Setup.
pub fn check_environment() -> Vec<PreflightCheck> {
    let os_ok = platform_supported();
    let mut checks = vec![PreflightCheck {
        name: "系统兼容性",
        message: if os_ok {
            "Windows 10 1809 或更高版本，64 位系统。".into()
        } else {
            "需要 Windows 10 1809 或更高版本的 64 位系统。".into()
        },
        passed: os_ok,
    }];
    if super::UNINSTALL_ONLY {
        return checks;
    }
    match inspect_payload() {
        Ok(payload) => checks.push(PreflightCheck {
            name: "安装文件",
            message: format!(
                "程序文件可读取，共 {} 个文件（{:.1} MiB）。",
                payload.files,
                payload.uncompressed_bytes as f64 / 1_048_576.0
            ),
            passed: true,
        }),
        Err(error) => checks.push(PreflightCheck {
            name: "安装文件",
            message: if EMBEDDED_PAYLOAD.is_empty() {
                "此开发版本未包含程序文件。请使用打包脚本生成完整安装包。".into()
            } else {
                format!("安装包无法读取：{error}")
            },
            passed: false,
        }),
    }
    if uninstaller_bytes().is_empty() {
        checks.push(PreflightCheck {
            name: "卸载程序",
            message: "此构建未包含卸载程序，请使用正式打包脚本生成安装包。".into(),
            passed: false,
        });
    }
    checks
}

fn operation_lock() -> io::Result<dock_platform_windows::SingleInstance> {
    use dock_platform_windows::SingleInstanceOutcome;
    match dock_platform_windows::SingleInstance::acquire_named(r"Local\Glide-Dock.Setup.Operation")
    {
        SingleInstanceOutcome::Acquired(guard) => Ok(guard),
        SingleInstanceOutcome::AlreadyRunning => {
            Err(io::Error::other("另一个 Glide-Dock 安装操作正在进行。"))
        }
        SingleInstanceOutcome::Failed(error) => Err(io::Error::other(error)),
    }
}

fn request_dock_shutdown(install_directory: &Path) -> io::Result<()> {
    for title in [
        "Glide-Dock",
        "Glide-Dock 设置",
        "建议开启内置管理员审批模式",
        "检测到管理员权限",
    ] {
        if let Some(hwnd) = dock_platform_windows::find_window_by_title(title) {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if pid != 0
                && let Ok(process) =
                    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            {
                let mut buffer = vec![0u16; 32_768];
                let mut length = buffer.len() as u32;
                let ok = unsafe {
                    QueryFullProcessImageNameW(
                        process,
                        PROCESS_NAME_WIN32,
                        PWSTR(buffer.as_mut_ptr()),
                        &mut length,
                    )
                };
                let _ = unsafe { CloseHandle(process) };
                if ok.is_ok() {
                    let executable =
                        PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
                    if executable
                        .parent()
                        .is_some_and(|parent| is_at_or_below(parent, install_directory))
                    {
                        request_shutdown_window(hwnd)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn request_shutdown_window(hwnd: HWND) -> io::Result<()> {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    unsafe {
        PostMessageW(
            Some(hwnd),
            WM_CLOSE,
            windows::Win32::Foundation::WPARAM(0),
            LPARAM(0),
        )
    }
    .map_err(io::Error::other)?;
    if pid == 0 {
        return Ok(());
    }
    let process = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }
    .map_err(io::Error::other)?;
    let _guard = ProcessHandle(process);
    match unsafe { WaitForSingleObject(process, 10_000) } {
        WAIT_OBJECT_0 => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "请先关闭 Glide-Dock 后重试安装。",
        )),
    }
}

pub(super) fn remove_install_tree(directory: &Path, parent: &Path) -> io::Result<()> {
    match fs::symlink_metadata(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(_) => (),
    }
    let requested = local_path(directory)?;
    let expected_parent = local_path(parent)?;
    if !equal_path(
        requested.parent().ok_or_else(invalid_directory)?,
        &expected_parent,
    ) || !equal_path(existing_ancestor(&expected_parent)?, &expected_parent)
        || requested
            .file_name()
            .is_none_or(|name| !safe_component(name))
    {
        return Err(invalid_directory());
    }
    let metadata = fs::symlink_metadata(&requested)?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "拒绝删除重解析目录或非目录路径。",
        ));
    }
    fs::remove_dir_all(requested)
}

pub(super) fn unique_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_nanos())
        .unwrap_or(0)
}

pub(super) fn wide_path(path: &Path) -> Vec<u16> {
    wide_os(path.as_os_str())
}

pub(super) fn wide_os(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

pub(super) fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
