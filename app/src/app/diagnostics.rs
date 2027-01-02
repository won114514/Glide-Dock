//! Diagnostics collection and clipboard export helpers for the settings host.

use std::path::{Path, PathBuf};

use dock_core::FontCatalogEntry;
use dock_core::models::DockFont;
use dock_core::settings_ipc::SettingsDiagnosticsView;
use dock_platform_windows::{
    collect_device_profile, find_font_by_id, is_elevated, is_low_integrity,
    registry::Key,
    startup::{self, StartupMode},
    wide,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, HANDLE, HGLOBAL, HWND,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX, PSAPI_WORKING_SET_INFORMATION,
    QueryWorkingSet,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE,
};
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
#[cfg(any(debug_assertions, feature = "preview"))]
use windows::Win32::System::Threading::{GR_GDIOBJECTS, GR_USEROBJECTS, GetGuiResources};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::PCWSTR;

use super::DockApp;

const GUARD_MUTEX_NAME: &str = r"Local\Glide-Dock.Guard";
const SYNCHRONIZE_RIGHT: u32 = 0x0010_0000;
const UAC_REGISTRY_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
const APP_COMPAT_REGISTRY_KEY: &str =
    r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";

pub(super) const BUILTIN_ADMIN_COMMAND_TEXT: &str = r#"reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System" /v FilterAdministratorToken /t REG_DWORD /d 1 /f"#;

fn startup_mode_label(mode: StartupMode) -> &'static str {
    if cfg!(feature = "store") {
        return "Microsoft Store 自启";
    }
    match mode {
        StartupMode::Task => "登录任务",
        StartupMode::Run => "兼容启动",
    }
}

fn describe_dock_font_pair(
    zh: &DockFont,
    en: &DockFont,
    catalog: &[FontCatalogEntry],
) -> (String, String) {
    let zh_desc = if zh.is_system() {
        "Windows 系统字体".to_string()
    } else if let Some(entry) = find_font_by_id(catalog, zh.as_id()) {
        format!("{} [{}]", entry.name, entry.id)
    } else {
        format!("{}（未在目录找到，已回退系统字体）", zh.as_id())
    };
    let en_desc = if en.is_system() {
        "Windows 系统字体（Segoe UI）".to_string()
    } else if en.is_follow_zh() {
        "跟随所选中文字体".to_string()
    } else if let Some(entry) = find_font_by_id(catalog, en.as_id()) {
        format!("{} [{}]", entry.name, entry.id)
    } else {
        format!("{}（未在目录找到，已回退系统字体）", en.as_id())
    };
    (zh_desc, en_desc)
}

struct ProcessMemorySnapshot {
    private_working_set: Option<usize>,
    working_set: usize,
    private_commit: Option<usize>,
}

#[derive(Clone)]
pub(super) struct StaticDiagnostics {
    version: String,
    pid: String,
    exe_path: String,
    config_path: String,
    log_dir: String,
    privilege: &'static str,
    uac: String,
    compatibility: String,
    shortcut: String,
    startup: String,
    pub(super) startup_state: Option<(bool, StartupMode)>,
}

fn process_memory_snapshot(buffer: &mut Vec<usize>) -> Option<ProcessMemorySnapshot> {
    let process = unsafe { GetCurrentProcess() };
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    unsafe {
        GetProcessMemoryInfo(
            process,
            (&raw mut counters).cast(),
            size_of_val(&counters) as u32,
        )
        .ok()?;
    }
    let private_working_set = query_private_working_set_bytes(process, buffer);
    Some(ProcessMemorySnapshot {
        private_working_set,
        working_set: counters.WorkingSetSize,
        private_commit: (counters.PrivateUsage > 0).then_some(counters.PrivateUsage),
    })
}

fn query_private_working_set_bytes(process: HANDLE, buffer: &mut Vec<usize>) -> Option<usize> {
    let mut sys_info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut sys_info) };
    let page_size = usize::try_from(sys_info.dwPageSize).ok()?.max(4096);

    let mut capacity_entries = buffer.len().saturating_sub(1).max(16_384);
    for _ in 0..3 {
        let words = 1usize.checked_add(capacity_entries)?;
        let byte_len = words.checked_mul(std::mem::size_of::<usize>())?;
        if buffer.len() < words {
            buffer.resize(words, 0);
        } else {
            buffer.truncate(words);
        }
        let info = buffer.as_mut_ptr().cast::<PSAPI_WORKING_SET_INFORMATION>();
        let ok = unsafe { QueryWorkingSet(process, info.cast(), byte_len as u32) };
        let count = unsafe { (*info).NumberOfEntries };
        if ok.is_ok() {
            // Bit 8 of PSAPI_WORKING_SET_BLOCK is the `Shared` flag on Windows.
            const SHARED_FLAG: usize = 1 << 8;
            let entries = unsafe {
                std::slice::from_raw_parts(buffer.as_ptr().add(1), count.min(capacity_entries))
            };
            let private_pages = entries
                .iter()
                .filter(|&&flags| (flags & SHARED_FLAG) == 0)
                .count();
            return Some(private_pages.saturating_mul(page_size));
        }
        if count > capacity_entries {
            capacity_entries = count.saturating_add(2048);
        } else {
            return None;
        }
    }
    None
}

fn guard_mutex_status() -> &'static str {
    let name = wide(GUARD_MUTEX_NAME);
    match unsafe {
        OpenMutexW(
            SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZE_RIGHT),
            false,
            PCWSTR(name.as_ptr()),
        )
    } {
        Ok(handle) => {
            unsafe {
                let _ = CloseHandle(handle);
            }
            "运行中"
        }
        Err(error) if error.code() == ERROR_ACCESS_DENIED.to_hresult() => "运行中",
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => "未运行",
        Err(_) => "无法读取",
    }
}

fn format_memory_summary(snapshot: Option<ProcessMemorySnapshot>) -> String {
    let Some(snapshot) = snapshot else {
        return "不可用".into();
    };
    let ws_mib = snapshot.working_set as f64 / 1_048_576.0;
    match (snapshot.private_working_set, snapshot.private_commit) {
        (Some(private_ws), Some(private_commit)) => {
            let priv_mib = private_ws as f64 / 1_048_576.0;
            let commit_mib = private_commit as f64 / 1_048_576.0;
            format!("专用 {priv_mib:.1} MiB / 提交 {commit_mib:.1} MiB（工作集 {ws_mib:.1} MiB）")
        }
        (Some(private_ws), None) => {
            let priv_mib = private_ws as f64 / 1_048_576.0;
            format!("专用 {priv_mib:.1} MiB（工作集 {ws_mib:.1} MiB）")
        }
        (None, Some(private_commit)) => {
            let commit_mib = private_commit as f64 / 1_048_576.0;
            format!("工作集 {ws_mib:.1} MiB（提交 {commit_mib:.1} MiB）")
        }
        (None, None) => format!("工作集 {ws_mib:.1} MiB"),
    }
}

#[cfg(any(debug_assertions, feature = "preview"))]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ProcessResourceMetrics {
    pub(super) private_ws_kib: u64,
    pub(super) private_commit_kib: u64,
    pub(super) working_set_kib: u64,
    pub(super) gdi_handles: u32,
    pub(super) user_handles: u32,
}

#[cfg(any(debug_assertions, feature = "preview"))]
pub(super) fn process_resource_metrics() -> ProcessResourceMetrics {
    let mut scratch = Vec::new();
    let snapshot = process_memory_snapshot(&mut scratch);
    let process = unsafe { GetCurrentProcess() };
    ProcessResourceMetrics {
        private_ws_kib: snapshot
            .as_ref()
            .and_then(|s| s.private_working_set)
            .unwrap_or(0) as u64
            / 1024,
        private_commit_kib: snapshot
            .as_ref()
            .and_then(|s| s.private_commit)
            .unwrap_or(0) as u64
            / 1024,
        working_set_kib: snapshot.as_ref().map_or(0, |s| s.working_set) as u64 / 1024,
        gdi_handles: unsafe { GetGuiResources(process, GR_GDIOBJECTS) },
        user_handles: unsafe { GetGuiResources(process, GR_USEROBJECTS) },
    }
}

struct ClipboardSession;

impl ClipboardSession {
    fn open(owner: HWND) -> std::io::Result<Self> {
        unsafe { OpenClipboard(Some(owner)) }.map_err(std::io::Error::other)?;
        Ok(Self)
    }
}

impl Drop for ClipboardSession {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct ClipboardMemory(Option<HGLOBAL>);

impl Drop for ClipboardMemory {
    fn drop(&mut self) {
        if let Some(memory) = self.0.take() {
            unsafe {
                let _ = windows::Win32::Foundation::GlobalFree(Some(memory));
            }
        }
    }
}

pub(super) fn copy_diagnostics(owner: HWND, text: &str) -> std::io::Result<()> {
    set_clipboard_text(owner, text)
}

pub(super) fn set_clipboard_text(owner: HWND, text: &str) -> std::io::Result<()> {
    let _clipboard = ClipboardSession::open(owner)?;
    unsafe { EmptyClipboard() }.map_err(std::io::Error::other)?;

    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, text.len() * std::mem::size_of::<u16>()) }
        .map_err(std::io::Error::other)?;
    let mut memory = ClipboardMemory(Some(memory));
    let Some(handle) = memory.0 else {
        return Err(std::io::Error::other("clipboard memory is missing"));
    };
    let buffer = unsafe { GlobalLock(handle) };
    if buffer.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(
            text.as_ptr().cast::<u8>(),
            buffer.cast(),
            text.len() * std::mem::size_of::<u16>(),
        );
        let _ = GlobalUnlock(handle);
    }
    unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(handle.0))) }
        .map_err(std::io::Error::other)?;
    memory.0 = None;
    Ok(())
}

fn diagnostic_dword(root: HKEY, path: &str, name: &str) -> std::io::Result<Option<u32>> {
    let Some(key) = Key::open(root, path, KEY_QUERY_VALUE)? else {
        return Ok(None);
    };
    key.dword(name)
}

fn diagnostic_executable_registry_value() -> String {
    let Ok(executable) = std::env::current_exe() else {
        return "无法读取程序路径".into();
    };
    match Key::open(HKEY_CURRENT_USER, APP_COMPAT_REGISTRY_KEY, KEY_QUERY_VALUE).and_then(|key| {
        key.map(|key| key.text(&executable.to_string_lossy()))
            .transpose()
            .map(Option::flatten)
    }) {
        Ok(Some(value)) if !value.trim().is_empty() => value,
        Ok(_) => "未设置".into(),
        Err(error) => format!("读取失败：{error}"),
    }
}

fn diagnostic_start_menu_shortcut() -> String {
    ["APPDATA", "PROGRAMDATA"]
        .into_iter()
        .filter_map(|variable| std::env::var_os(variable).map(PathBuf::from))
        .map(|root| root.join("Microsoft/Windows/Start Menu/Programs/Glide-Dock/Glide-Dock.lnk"))
        .find(|path| path.is_file())
        .map_or_else(|| "未找到".into(), |path| path.display().to_string())
}

pub(super) struct Sample {
    info: StaticDiagnostics,
    profile: dock_platform_windows::DeviceProfile,
    buffer: Vec<usize>,
    memory: String,
    explorer_pid: u32,
    guard: &'static str,
}

fn collect_sample(
    path: &Path,
    cached: Option<StaticDiagnostics>,
    profile: Option<dock_platform_windows::DeviceProfile>,
    mut buffer: Vec<usize>,
) -> Sample {
    let info = cached.unwrap_or_else(|| {
        let exe_path = std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "不可用".into());
        let config_path = path.display().to_string();
        let registration = startup::query(path.parent().unwrap_or_else(|| Path::new(".")));
        let startup_state = registration.as_ref().ok().map(|s| (s.enabled, s.preferred));
        let startup = registration
            .map(|state| {
                if state.enabled {
                    let executable = state
                        .executable
                        .as_deref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "目标路径未知".into());
                    format!(
                        "已启用（{}；{executable}）",
                        startup_mode_label(state.preferred)
                    )
                } else {
                    "未启用".into()
                }
            })
            .unwrap_or_else(|error| format!("读取失败：{error}"));
        let privilege = if is_low_integrity() {
            "低完整性；拖放和配置写入可能受限"
        } else if is_elevated() {
            "管理员权限；拖入普通用户文件可能被 Windows 拦截"
        } else {
            "普通用户权限"
        };
        let uac = diagnostic_dword(HKEY_LOCAL_MACHINE, UAC_REGISTRY_KEY, "EnableLUA").map_or_else(
            |error| format!("读取失败：{error}"),
            |value| match value {
                Some(1) => "已开启".into(),
                Some(0) => "已关闭".into(),
                Some(_) => "值异常".into(),
                None => "未配置".into(),
            },
        );
        StaticDiagnostics {
            version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id().to_string(),
            exe_path,
            config_path,
            log_dir: dock_storage::log_dir().display().to_string(),
            privilege,
            uac,
            compatibility: diagnostic_executable_registry_value(),
            shortcut: diagnostic_start_menu_shortcut(),
            startup,
            startup_state,
        }
    });
    let memory = format_memory_summary(process_memory_snapshot(&mut buffer));
    let mut explorer_pid = 0;
    unsafe {
        let _ = GetWindowThreadProcessId(GetShellWindow(), Some(&mut explorer_pid));
    }
    let guard = guard_mutex_status();
    Sample {
        info,
        profile: profile.unwrap_or_else(collect_device_profile),
        buffer,
        memory,
        explorer_pid,
        guard,
    }
}

impl DockApp {
    pub(super) fn invalidate_static_diagnostics(&mut self) {
        self.static_diagnostics = None;
        // Dropping the receiver prevents an older sample from overwriting a new session.
        self.diagnostics_rx = None;
    }

    pub(super) fn settings_diagnostics_view(&mut self) -> SettingsDiagnosticsView {
        self.request_diagnostics();
        self.diagnostics_cache.clone()
    }

    pub(super) fn request_diagnostics(&mut self) {
        if self.diagnostics_rx.is_some() {
            return;
        }
        let target = self.hwnd.0 as isize;
        let path = self.store.path().to_owned();
        let cached = self.static_diagnostics.clone();
        let profile = self.device_profile.get().cloned();
        let buffer = std::mem::take(&mut self.working_set_buf);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("glide-diagnostics".into())
            .spawn(move || {
                let sample = collect_sample(&path, cached, profile, buffer);
                if tx.send(sample).is_ok() {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            Some(HWND(target as *mut _)),
                            super::WM_APP_DIAGNOSTICS,
                            windows::Win32::Foundation::WPARAM(0),
                            windows::Win32::Foundation::LPARAM(0),
                        );
                    }
                }
            });
        if let Err(error) = worker {
            self.copy_report = false;
            tracing::warn!(%error,"diagnostics worker unavailable");
        } else {
            self.diagnostics_rx = Some(rx);
        }
    }

    pub(crate) fn on_diagnostics_ready(&mut self) {
        let Some(rx) = self.diagnostics_rx.as_ref() else {
            return;
        };
        let Ok(sample) = rx.try_recv() else {
            return;
        };
        self.diagnostics_rx = None;
        let include_report = std::mem::take(&mut self.copy_report);
        let view = self.finish_sample(sample, include_report);
        self.diagnostics_cache = view.clone();
        self.publish_diagnostics(view, include_report);
    }

    fn finish_sample(&mut self, sample: Sample, include_report: bool) -> SettingsDiagnosticsView {
        let Sample {
            info,
            profile,
            buffer,
            memory,
            explorer_pid,
            guard,
        } = sample;
        self.working_set_buf = buffer;
        let static_info = self.static_diagnostics.insert(info);
        let profile = self.device_profile.get_or_init(|| profile);
        let executable = static_info.exe_path.clone();
        let config = static_info.config_path.clone();
        let startup = static_info.startup.clone();
        let privilege = static_info.privilege;
        let uac = static_info.uac.clone();
        let compatibility = static_info.compatibility.clone();
        let shortcut = static_info.shortcut.clone();
        let version = static_info.version.clone();
        let pid = static_info.pid.clone();
        let log_dir_str = static_info.log_dir.clone();

        let (dock_zh_desc, dock_en_desc) = describe_dock_font_pair(
            &self.active_dock_font,
            &self.active_dock_font_en,
            &self.font_catalog,
        );
        let explorer_pid_str = if explorer_pid == 0 {
            "不可用".to_string()
        } else {
            explorer_pid.to_string()
        };

        let device_model = match (profile.manufacturer.trim(), profile.device_model.trim()) {
            ("", "") => profile.device_name.clone(),
            ("", model) => model.to_string(),
            (mfr, "") => mfr.to_string(),
            (mfr, model) if model.starts_with(mfr) => model.to_string(),
            (mfr, model) => format!("{mfr} {model}"),
        };
        let os_version = profile.os_version.clone();
        let ram_gb = profile.memory_total_mb as f64 / 1024.0;
        let cpu_memory = if profile.cpu_model.is_empty() {
            format!("{} 核心 / {:.1} GB 内存", profile.cpu_cores, ram_gb)
        } else {
            format!(
                "{}（{} 核心 / {:.1} GB）",
                profile.cpu_model, profile.cpu_cores, ram_gb
            )
        };
        let gpu_name = if profile.gpu_name.is_empty() {
            "未知显卡".to_string()
        } else if profile.gpu_vram_mb > 0 {
            format!("{}（{} MB 显存）", profile.gpu_name, profile.gpu_vram_mb)
        } else {
            profile.gpu_name.clone()
        };
        let displays = if profile.displays.is_empty() {
            "未检测到显示器".to_string()
        } else {
            profile
                .displays
                .iter()
                .map(|d| {
                    let primary = if d.is_primary { "主屏 " } else { "" };
                    format!(
                        "{}{}×{} @{}Hz ({}%)",
                        primary,
                        d.width,
                        d.height,
                        d.refresh_hz,
                        (d.dpi_scale * 100.0).round() as u32
                    )
                })
                .collect::<Vec<_>>()
                .join("；")
        };
        let renderer_mode = if self.presenter.gpu_active() {
            "Direct2D GPU 硬件加速".to_string()
        } else if self.config.appearance.render_mode != dock_core::models::RenderMode::Cpu
            && self.presenter.gpu_fallback_occurred()
        {
            "tiny-skia CPU（GPU 已自动降级）".to_string()
        } else {
            "tiny-skia CPU".to_string()
        };
        let renderer_mode = format!(
            "{} · {renderer_mode}",
            self.config.appearance.render_mode.label()
        );
        let report = if include_report {
            format!(
                "版本：{}\n设备型号：{}\n操作系统：{}\nCPU / 内存：{}\n显卡：{}\n显示器：{}\n当前渲染引擎：{}\n进程 ID：{}\n内存占用：{}\n中文字体：{}\n英文字体：{}\n运行权限：{}\nExplorer 进程 ID：{}\n守护进程：{}\nUAC：{}\n开机启动：{}\n呼出快捷键：{}\n开始菜单快捷方式：{}\n兼容性标记：{}\n程序路径：{}\n配置文件：{}\n日志目录：{}\n",
                version,
                device_model,
                os_version,
                cpu_memory,
                gpu_name,
                displays,
                renderer_mode,
                pid,
                memory,
                dock_zh_desc,
                dock_en_desc,
                privilege,
                explorer_pid_str,
                guard,
                uac,
                startup,
                self.toggle_hotkey_status.status,
                shortcut,
                compatibility,
                executable,
                config,
                log_dir_str
            )
        } else {
            String::new()
        };
        SettingsDiagnosticsView {
            version,
            pid,
            memory,
            privilege: privilege.to_string(),
            uac,
            guard: guard.to_string(),
            explorer_pid: explorer_pid_str,
            startup,
            dock_zh_font: dock_zh_desc,
            dock_en_font: dock_en_desc,
            compatibility,
            shortcut,
            exe_path: executable,
            config_path: config,
            log_dir: log_dir_str,
            report,
            device_model,
            os_version,
            cpu_memory,
            gpu_name,
            displays,
            renderer_mode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_snapshot_reports_bounded_private_working_set() {
        let mut scratch = Vec::new();
        let snapshot = process_memory_snapshot(&mut scratch).expect("process memory info");
        assert!(snapshot.working_set > 0);
        let private_ws = snapshot
            .private_working_set
            .expect("QueryWorkingSet returns private working set");
        assert!(private_ws > 0);
        assert!(private_ws <= snapshot.working_set);
    }

    #[test]
    fn format_memory_summary_prefers_private_and_total_working_set() {
        let formatted = format_memory_summary(Some(ProcessMemorySnapshot {
            private_working_set: Some(4 * 1_048_576),
            working_set: 21 * 1_048_576,
            private_commit: Some(8 * 1_048_576),
        }));
        assert_eq!(formatted, "专用 4.0 MiB / 提交 8.0 MiB（工作集 21.0 MiB）");
        let without_commit = format_memory_summary(Some(ProcessMemorySnapshot {
            private_working_set: Some(4 * 1_048_576),
            working_set: 21 * 1_048_576,
            private_commit: None,
        }));
        assert_eq!(without_commit, "专用 4.0 MiB（工作集 21.0 MiB）");
    }

    #[test]
    fn wm_app_diagnostics_dispatches_sample_to_cache() {
        crate::app::with_test_dock(1, |app| {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let sample = collect_sample(app.store.path(), None, None, Vec::new());
            tx.send(sample).expect("send sample");
            app.diagnostics_rx = Some(rx);
            app.handle_message(
                app.hwnd,
                super::super::WM_APP_DIAGNOSTICS,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
            assert!(app.diagnostics_rx.is_none());
            assert!(!app.diagnostics_cache.version.is_empty());
            assert!(!app.diagnostics_cache.pid.is_empty());
            assert!(!app.diagnostics_cache.renderer_mode.is_empty());
        });
    }
}
