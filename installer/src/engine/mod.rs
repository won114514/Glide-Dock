//! Setup, upgrade, and uninstall operations, independent of the installer window.

use std::collections::{HashMap, HashSet};
#[cfg(not(glide_uninstaller))]
use std::ffi::OsStr;
use std::fs;
use std::io;
#[cfg(not(glide_uninstaller))]
use std::io::Cursor;
#[cfg(not(glide_uninstaller))]
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, OpenEventW, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, SetEvent, TerminateProcess,
};
#[cfg(not(glide_uninstaller))]
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_ProgramFiles};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, PCWSTR, PWSTR};
#[cfg(not(glide_uninstaller))]
use zip::ZipArchive;

#[cfg(not(glide_uninstaller))]
mod apps;
#[cfg(not(glide_uninstaller))]
mod install;
mod registry;
mod shortcuts;
mod uninstall;
mod validation;

#[cfg(all(test, not(glide_uninstaller)))]
#[path = "../flow_tests.rs"]
mod flow_tests;

#[cfg(not(glide_uninstaller))]
pub use apps::{create_first_run_config, scan_installed_apps};
#[cfg(not(glide_uninstaller))]
pub use install::{install, install_selected_fonts};
pub use registry::find_install;
pub use uninstall::{remove_user_data, uninstall};
pub use validation::verify_uninstall_target;
#[cfg(not(glide_uninstaller))]
pub use validation::{resolve_install_target, validate_capacity};

#[cfg(not(glide_uninstaller))]
use self::embedded_payload::{EMBEDDED_PAYLOAD, EMBEDDED_UNINSTALLER};
#[cfg(not(glide_uninstaller))]
use crate::unique_nanos;
#[cfg(not(glide_uninstaller))]
use shortcuts::known_folder;
#[cfg(not(glide_uninstaller))]
use validation::payload_path;
use validation::{
    equal_path, existing_ancestor, invalid_directory, is_at_or_below, local_path, safe_component,
};

pub(super) const PRODUCT: &str = "Glide-Dock";
pub(super) const UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide-Dock";
pub(super) const LEGACY_UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{9C6F1D7A-4B23-4D8E-9C1A-6E2F0A7B3C51}_is1";
#[cfg(not(glide_uninstaller))]
pub(super) const UNINSTALL_EXE: &str = "Glide-Dock 卸载程序.exe";
#[cfg(not(glide_uninstaller))]
pub(super) const MINIMUM_FREE_SPACE: u64 = 256 * 1024 * 1024;

#[cfg(not(glide_uninstaller))]
mod embedded_payload {
    include!(concat!(env!("OUT_DIR"), "/embedded_payload.rs"));
}

#[cfg(not(glide_uninstaller))]
fn payload_bytes() -> &'static [u8] {
    #[cfg(all(test, not(glide_uninstaller)))]
    if flow_tests::sandbox_active() {
        return flow_tests::payload();
    }
    EMBEDDED_PAYLOAD
}

#[cfg(not(glide_uninstaller))]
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

#[cfg(not(glide_uninstaller))]
impl InstallScope {
    pub fn id(self) -> &'static str {
        match self {
            Self::CurrentUser => "current-user",
            Self::AllUsers => "all-users",
        }
    }
}

/// Choices made in the installation wizard.
#[cfg(not(glide_uninstaller))]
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
    #[serde(default)]
    pub font_route_mode: dock_core::ReleaseRouteMode,
    pub update: bool,
}

/// An optional, already installed application that can be added to the Dock.
#[cfg(not(glide_uninstaller))]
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
#[cfg(not(glide_uninstaller))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadInfo {
    pub files: usize,
    pub uncompressed_bytes: u64,
}

/// Suggested installation location for the selected scope.
#[cfg(not(glide_uninstaller))]
pub fn default_install_directory(scope: InstallScope) -> io::Result<PathBuf> {
    let base = match scope {
        InstallScope::CurrentUser => known_folder(&FOLDERID_LocalAppData)?.join("Programs"),
        InstallScope::AllUsers => known_folder(&FOLDERID_ProgramFiles)?,
    };
    Ok(base.join(PRODUCT))
}

/// Reads the embedded payload index without extracting any files.
pub fn installer_ready() -> bool {
    #[cfg(glide_uninstaller)]
    {
        false
    }
    #[cfg(not(glide_uninstaller))]
    {
        !uninstaller_bytes().is_empty() && inspect_payload().is_ok()
    }
}

#[cfg(not(glide_uninstaller))]
pub fn update_eligibility(record: &InstallRecord) -> super::version::UpdateEligibility {
    super::version::check(record.version.as_deref(), env!("CARGO_PKG_VERSION"))
}

#[cfg(not(glide_uninstaller))]
pub fn ensure_update_allowed(options: &InstallOptions) -> io::Result<()> {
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

#[cfg(not(glide_uninstaller))]
pub(super) fn inspect_payload() -> Result<PayloadInfo, String> {
    #[cfg(all(test, not(glide_uninstaller)))]
    if flow_tests::sandbox_active() {
        return inspect_payload_uncached().map_err(|error| error.to_string());
    }
    static CACHE: std::sync::OnceLock<Result<PayloadInfo, String>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| inspect_payload_uncached().map_err(|error| error.to_string()))
        .clone()
}

#[cfg(not(glide_uninstaller))]
fn inspect_payload_uncached() -> zip::result::ZipResult<PayloadInfo> {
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
                "payload size overflow".into(),
            ))?;
    }
    if !has_dock {
        return Err(zip::result::ZipError::InvalidArchive(
            "Glide-Dock executable is missing".into(),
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
    #[cfg(not(glide_uninstaller))]
    let mut checks = vec![PreflightCheck {
        name: "系统兼容性",
        message: if os_ok {
            "Windows 10 1809 或更高版本，64 位系统。".into()
        } else {
            "需要 Windows 10 1809 或更高版本的 64 位系统。".into()
        },
        passed: os_ok,
    }];
    #[cfg(glide_uninstaller)]
    let checks = vec![PreflightCheck {
        name: "系统兼容性",
        message: if os_ok {
            "Windows 10 1809 或更高版本，64 位系统。".into()
        } else {
            "需要 Windows 10 1809 或更高版本的 64 位系统。".into()
        },
        passed: os_ok,
    }];
    #[cfg(not(glide_uninstaller))]
    {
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
                message: if payload_bytes().is_empty() {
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
    }
    checks
}

fn operation_lock() -> io::Result<dock_platform_windows::SingleInstance> {
    use dock_platform_windows::SingleInstanceOutcome;
    match dock_platform_windows::SingleInstance::acquire_named(
        dock_platform_windows::SETUP_OPERATION_MUTEX,
    ) {
        SingleInstanceOutcome::Acquired(guard) => Ok(guard),
        SingleInstanceOutcome::AlreadyRunning => {
            Err(io::Error::other("另一个 Glide-Dock 安装操作正在进行。"))
        }
        SingleInstanceOutcome::Failed(error) => Err(io::Error::other(error)),
    }
}

#[derive(Debug, Clone)]
struct RunningInstallProcess {
    pid: u32,
    exe_name: String,
    is_dock: bool,
}

fn find_processes_in_dir(install_directory: &Path) -> Vec<RunningInstallProcess> {
    if !install_directory.exists() {
        return Vec::new();
    }
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(handle) => ProcessHandle(handle),
        Err(_) => return Vec::new(),
    };

    let my_pid = std::process::id();
    let mut entries = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok() {
        loop {
            entries.push((entry.th32ProcessID, entry.th32ParentProcessID));
            if unsafe { Process32NextW(snapshot.0, &mut entry) }.is_err() {
                break;
            }
        }
    }

    let my_parent_pid = entries
        .iter()
        .find_map(|(pid, parent)| (*pid == my_pid && *parent != 0).then_some(*parent));

    let mut buffer = vec![0u16; 32_768];
    let mut found = Vec::new();
    for (pid, _) in entries {
        if pid == 0 || pid == my_pid || Some(pid) == my_parent_pid {
            continue;
        }
        let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            continue;
        };
        let _guard = ProcessHandle(process);
        let mut length = buffer.len() as u32;
        if unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            )
        }
        .is_err()
        {
            continue;
        }
        let executable = PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
        if executable
            .parent()
            .is_some_and(|parent| is_at_or_below(parent, install_directory))
        {
            let exe_name = executable
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "glide-dock.exe".into());
            let is_dock = exe_name.eq_ignore_ascii_case("glide-dock.exe");
            found.push(RunningInstallProcess {
                pid,
                exe_name,
                is_dock,
            });
        }
    }
    found
}

unsafe extern "system" fn collect_top_level_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<(HWND, u32)>) };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid != 0 {
        list.push((hwnd, pid));
    }
    BOOL(1)
}

fn enumerate_windows_for_pids(pids: &HashSet<u32>) -> Vec<(HWND, u32)> {
    let mut windows = Vec::<(HWND, u32)>::new();
    let ptr = (&mut windows as *mut Vec<(HWND, u32)>) as isize;
    unsafe {
        let _ = EnumWindows(Some(collect_top_level_window), LPARAM(ptr));
    }
    windows.retain(|(_, pid)| pids.contains(pid));
    windows
}

fn signal_guard_stop_event() {
    let wide_name = dock_platform_windows::wide(dock_platform_windows::GUARD_STOP_EVENT);
    if let Ok(event) = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide_name.as_ptr())) }
    {
        let _guard = ProcessHandle(event);
        unsafe {
            let _ = SetEvent(event);
        }
    }
}

fn terminate_process_pid(pid: u32) {
    if let Ok(handle) = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) }
    {
        let _guard = ProcessHandle(handle);
        unsafe {
            let _ = TerminateProcess(handle, 1);
        }
    }
}

fn request_dock_shutdown(install_directory: &Path) -> io::Result<()> {
    let initial = find_processes_in_dir(install_directory);
    if initial.is_empty() {
        return Ok(());
    }

    // Phase 1: ask our cooperative --guard watchdog (if any) to exit without restarting.
    signal_guard_stop_event();

    // Phase 2 & 3: post WM_CLOSE to all top-level windows owned by processes under
    // install_directory (satellite UI/dialogs first, then glide-dock.exe), waiting up to 6s.
    let role_by_pid: HashMap<u32, bool> = initial.iter().map(|p| (p.pid, p.is_dock)).collect();
    let pid_set: HashSet<u32> = role_by_pid.keys().copied().collect();
    let windows = enumerate_windows_for_pids(&pid_set);
    for is_dock_pass in [false, true] {
        for &(hwnd, pid) in &windows {
            if role_by_pid.get(&pid).copied() == Some(is_dock_pass) {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    let graceful_deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < graceful_deadline {
        if find_processes_in_dir(install_directory).is_empty() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // Phase 4: force-terminate remaining processes — windowless processes first so an
    // older v0.5.0 --guard without GUARD_STOP_EVENT cannot respawn glide-dock.exe.
    let remaining = find_processes_in_dir(install_directory);
    if remaining.is_empty() {
        return Ok(());
    }
    let remaining_pids: HashSet<u32> = remaining.iter().map(|p| p.pid).collect();
    let windowed_pids: HashSet<u32> = enumerate_windows_for_pids(&remaining_pids)
        .into_iter()
        .map(|(_, pid)| pid)
        .collect();
    for proc_info in remaining.iter().filter(|p| !windowed_pids.contains(&p.pid)) {
        terminate_process_pid(proc_info.pid);
    }
    for proc_info in remaining.iter().filter(|p| windowed_pids.contains(&p.pid)) {
        terminate_process_pid(proc_info.pid);
    }

    let force_deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < force_deadline {
        if find_processes_in_dir(install_directory).is_empty() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let final_remaining = find_processes_in_dir(install_directory);
    if final_remaining.is_empty() {
        return Ok(());
    }
    let summary = final_remaining
        .into_iter()
        .map(|p| format!("{} (PID {})", p.exe_name, p.pid))
        .collect::<Vec<_>>()
        .join("、");
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("无法关闭占用安装目录的进程：{summary}。请手动关闭后重试。"),
    ))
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

#[cfg(not(glide_uninstaller))]
pub(super) fn wide_path(path: &Path) -> Vec<u16> {
    wide_os(path.as_os_str())
}

#[cfg(not(glide_uninstaller))]
pub(super) fn wide_os(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
