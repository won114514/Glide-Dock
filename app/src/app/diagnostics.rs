//! Diagnostics collection and clipboard export helpers for the settings host.

use std::path::{Path, PathBuf};

use dock_core::FontCatalogEntry;
use dock_core::models::{AutoHideMode, DockFont, DockLayer};
use dock_core::settings_ipc::SettingsDiagnosticsView;
use dock_core::theme::{ResolvedTheme, ThemeMode};
use dock_platform_windows::{
    SingleInstance, SingleInstanceOutcome, find_font_by_id, is_elevated, is_low_integrity,
    registry::Key,
    short_hwid,
    startup::{self, StartupMode},
};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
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
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

use super::DockApp;

const GUARD_MUTEX_NAME: &str = r"Local\Glide-Dock.Guard";
const UAC_REGISTRY_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
const APP_COMPAT_REGISTRY_KEY: &str =
    r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";

pub(super) const BUILTIN_ADMIN_COMMAND_TEXT: &str = r#"reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System" /v FilterAdministratorToken /t REG_DWORD /d 1 /f"#;

fn startup_mode_label(mode: StartupMode) -> &'static str {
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

fn process_memory_snapshot() -> Option<ProcessMemorySnapshot> {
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
    let private_working_set = query_private_working_set_bytes(process);
    Some(ProcessMemorySnapshot {
        private_working_set,
        working_set: counters.WorkingSetSize,
        private_commit: (counters.PrivateUsage > 0).then_some(counters.PrivateUsage),
    })
}

fn query_private_working_set_bytes(process: HANDLE) -> Option<usize> {
    let mut sys_info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut sys_info) };
    let page_size = usize::try_from(sys_info.dwPageSize).ok()?.max(4096);

    let mut capacity_entries = 16_384usize;
    for _ in 0..3 {
        let header_size = std::mem::size_of::<usize>();
        let block_size = std::mem::size_of::<usize>();
        let byte_len = header_size + capacity_entries * block_size;
        let mut buffer = vec![0usize; byte_len / std::mem::size_of::<usize>()];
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

fn format_memory_summary(snapshot: Option<ProcessMemorySnapshot>) -> String {
    let Some(snapshot) = snapshot else {
        return "不可用".into();
    };
    let ws_mib = snapshot.working_set as f64 / 1_048_576.0;
    if let Some(private_ws) = snapshot.private_working_set {
        let priv_mib = private_ws as f64 / 1_048_576.0;
        format!("专用 {priv_mib:.1} MiB（工作集 {ws_mib:.1} MiB）")
    } else if let Some(private_commit) = snapshot.private_commit {
        let commit_mib = private_commit as f64 / 1_048_576.0;
        format!("工作集 {ws_mib:.1} MiB（提交 {commit_mib:.1} MiB）")
    } else {
        format!("工作集 {ws_mib:.1} MiB")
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

impl DockApp {
    pub(super) fn settings_diagnostics_view(&self) -> SettingsDiagnosticsView {
        let executable = std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "不可用".into());
        let config = self.store.path().display().to_string();
        let memory = format_memory_summary(process_memory_snapshot());
        let startup = startup::query(self.store.path().parent().unwrap_or_else(|| Path::new(".")))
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
        let mut explorer_pid = 0;
        unsafe {
            let _ = GetWindowThreadProcessId(GetShellWindow(), Some(&mut explorer_pid));
        }
        let guard = match SingleInstance::acquire_named(GUARD_MUTEX_NAME) {
            SingleInstanceOutcome::Acquired(instance) => {
                drop(instance);
                "未运行"
            }
            SingleInstanceOutcome::AlreadyRunning => "运行中",
            SingleInstanceOutcome::Failed(_) => "无法读取",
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
        let compatibility = diagnostic_executable_registry_value();
        let shortcut = diagnostic_start_menu_shortcut();
        let log_directory = dock_storage::log_dir();
        let (dock_zh_desc, dock_en_desc) = describe_dock_font_pair(
            &self.active_dock_font,
            &self.active_dock_font_en,
            &self.font_catalog,
        );
        let version = env!("CARGO_PKG_VERSION").to_string();
        let pid = std::process::id().to_string();
        let explorer_pid_str = if explorer_pid == 0 {
            "不可用".to_string()
        } else {
            explorer_pid.to_string()
        };
        let log_dir_str = log_directory.display().to_string();
        let profile = self.cloud.profile();
        let hwid_short = short_hwid(&profile.hwid);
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
        } else if self.config.appearance.gpu_acceleration && self.presenter.gpu_fallback_occurred()
        {
            "tiny-skia CPU（GPU 已自动降级）".to_string()
        } else {
            "tiny-skia CPU".to_string()
        };
        let report = format!(
            "版本：{}\n设备 ID（HWID）：{}\n设备型号：{}\n操作系统：{}\nCPU / 内存：{}\n显卡：{}\n显示器：{}\n当前渲染引擎：{}\n进程 ID：{}\n内存占用：{}\n中文字体：{}\n英文字体：{}\n运行权限：{}\nExplorer 进程 ID：{}\n守护进程：{}\nUAC：{}\n开机启动：{}\n呼出快捷键：{}\n开始菜单快捷方式：{}\n兼容性标记：{}\n程序路径：{}\n配置文件：{}\n日志目录：{}\n",
            version,
            hwid_short,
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
        );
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
            hwid_short,
            device_model,
            os_version,
            cpu_memory,
            gpu_name,
            displays,
            renderer_mode,
        }
    }

    pub(crate) fn runtime_diagnostics_snapshot(&self) -> serde_json::Value {
        let mem = process_memory_snapshot();
        let mut explorer_pid = 0;
        unsafe {
            let _ = GetWindowThreadProcessId(GetShellWindow(), Some(&mut explorer_pid));
        }
        let guard_running = matches!(
            SingleInstance::acquire_named(GUARD_MUTEX_NAME),
            SingleInstanceOutcome::AlreadyRunning
        );
        let uac_enabled = diagnostic_dword(HKEY_LOCAL_MACHINE, UAC_REGISTRY_KEY, "EnableLUA")
            .ok()
            .flatten()
            .map(|v| v == 1);
        let privilege_level = if is_low_integrity() {
            "low"
        } else if is_elevated() {
            "elevated"
        } else {
            "standard"
        };
        let startup_state =
            startup::query(self.store.path().parent().unwrap_or_else(|| Path::new("."))).ok();
        let (recent_log_count, recent_log_bytes, _) =
            crate::logging::recent_logs_summary(&dock_storage::log_dir());

        let theme_mode = match self.config.appearance.theme {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        };
        let resolved_theme = match self.theme {
            ResolvedTheme::Light => "light",
            ResolvedTheme::Dark => "dark",
        };
        let layer = match self.config.appearance.layer {
            DockLayer::Desktop => "desktop",
            DockLayer::Dynamic => "dynamic",
            DockLayer::Topmost => "topmost",
        };
        let auto_hide_mode = match self.config.behavior.auto_hide_mode {
            AutoHideMode::Always => "always",
            AutoHideMode::Smart => "smart",
        };

        serde_json::json!({
            "pid": std::process::id(),
            "uptimeSeconds": self.started_at.elapsed().as_secs(),
            "privateWorkingSetBytes": mem.as_ref().and_then(|m| m.private_working_set),
            "workingSetBytes": mem.as_ref().map(|m| m.working_set),
            "privateCommitBytes": mem.as_ref().and_then(|m| m.private_commit),
            "explorerPid": (explorer_pid != 0).then_some(explorer_pid),
            "guardRunning": guard_running,
            "privilegeLevel": privilege_level,
            "uacEnabled": uac_enabled,
            "rendererActive": if self.presenter.gpu_active() { "d2d_gpu" } else { "cpu" },
            "gpuAccelerationConfigured": self.config.appearance.gpu_acceleration,
            "gpuFallbackTriggered": self.presenter.gpu_fallback_occurred(),
            "frostedGlass": self.config.appearance.frosted_glass,
            "themeMode": theme_mode,
            "resolvedTheme": resolved_theme,
            "accentColor": serde_json::to_value(self.config.appearance.accent)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string)),
            "dockFontZh": self.config.appearance.dock_font.as_id(),
            "dockFontEn": self.config.appearance.dock_font_en.as_id(),
            "dockOpacity": (f64::from(self.config.appearance.opacity) * 100.0).round() as i64,
            "iconSize": self.config.appearance.icon_size,
            "layer": layer,
            "autoHide": self.config.behavior.auto_hide,
            "autoHideMode": auto_hide_mode,
            "edgeReveal": self.config.behavior.edge_reveal,
            "yieldToFullscreen": self.config.behavior.yield_to_fullscreen,
            "locked": self.config.behavior.locked,
            "motionEnabled": self.config.motion.enabled,
            "hoverPreset": serde_json::to_value(self.config.motion.hover_preset)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string)),
            "launchPreset": serde_json::to_value(self.config.motion.launch_preset)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string)),
            "toggleHotkeyStatus": self.toggle_hotkey_status.status,
            "dockItemCount": self.config.items.len(),
            "runningWindowCount": self.state.running.len(),
            "startupEnabled": startup_state.as_ref().map(|s| s.enabled),
            "startupMode": startup_state.as_ref().map(|s| startup_mode_label(s.preferred)),
            "compatibilityFlag": diagnostic_executable_registry_value(),
            "recentLogCount": recent_log_count,
            "recentLogBytes": recent_log_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_snapshot_reports_bounded_private_working_set() {
        let snapshot = process_memory_snapshot().expect("process memory info");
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
        assert_eq!(formatted, "专用 4.0 MiB（工作集 21.0 MiB）");
    }
}
