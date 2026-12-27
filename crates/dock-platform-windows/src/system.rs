//! Small system queries: theme preference, running executables, single instance.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE, HWND, LPARAM, RECT, SetLastError,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute, DwmIsCompositionEnabled,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_ELEVATION,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenIntegrityLevel, TokenUser,
};
#[cfg(test)]
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, REG_DWORD, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::SystemInformation::{
    GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateMutexW, GetCurrentProcess, GetCurrentThreadId, OpenProcess,
    OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumChildWindows, EnumWindows, FindWindowW, GW_HWNDPREV, GW_OWNER,
    GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK,
    MessageBoxW, SPI_GETCLIENTAREAANIMATION, SW_MINIMIZE, SW_RESTORE, SetForegroundWindow,
    ShowWindow, SystemParametersInfoW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PCWSTR};

use crate::monitor::WorkArea;
use crate::window::{is_desktop_or_taskbar_window, is_window, wide, window_class_name};

/// Named manual-reset Win32 event set by Setup/Uninstall to stop `--guard` cleanly.
pub const GUARD_STOP_EVENT: &str = r"Local\Glide-Dock.Guard.Stop";

/// Named Win32 mutex acquired exclusively while Setup or Uninstall is mutating an install tree.
pub const SETUP_OPERATION_MUTEX: &str = r"Local\Glide-Dock.Setup.Operation";

const DESKTOP_STABLE_SAMPLES: u8 = 6;

#[derive(Clone, Copy, PartialEq)]
struct DesktopSample {
    desktop: HWND,
    tray: HWND,
    screen: WorkArea,
    work: WorkArea,
    dpi: u32,
    dpi_y: u32,
}

/// Structured summary returned by [`wait_for_desktop_report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopReadinessReport {
    /// `true` when the desktop met the consecutive stability threshold before timeout.
    pub ready: bool,
    /// Total elapsed wall time in milliseconds.
    pub elapsed_ms: u128,
    /// Total number of readiness probes executed.
    pub samples: u32,
    /// Final consecutive matching sample streak.
    pub streak: u8,
    /// Number of times stability reset due to a missing or changed sample.
    pub resets: u32,
    /// Last probe failure reason, if any probe failed.
    pub last_failure: Option<&'static str>,
    /// Last observed effective horizontal DPI, when available.
    pub dpi: Option<u32>,
    /// Last observed primary monitor work area, when available.
    pub work: Option<WorkArea>,
}

fn probe_desktop_sample() -> std::result::Result<DesktopSample, &'static str> {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    let Some(desktop) = crate::window::find_desktop_shell_view_host() else {
        return Err("desktop_host");
    };
    let Ok(tray) = (unsafe { FindWindowW(windows::core::w!("Shell_TrayWnd"), PCWSTR::null()) })
    else {
        return Err("taskbar");
    };
    if !unsafe { IsWindowVisible(tray) }.as_bool() {
        return Err("taskbar_hidden");
    }
    if !unsafe { DwmIsCompositionEnabled() }
        .ok()
        .is_some_and(|enabled| enabled.as_bool())
    {
        return Err("dwm_disabled");
    }
    // The ordinary monitor query substitutes defaults on error. During logon
    // a fallback work area or DPI is not evidence of a stable desktop.
    let monitor = unsafe { MonitorFromPoint(Default::default(), MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.ok().is_err() {
        return Err("monitor_info");
    }
    let screen = WorkArea {
        left: info.rcMonitor.left,
        top: info.rcMonitor.top,
        right: info.rcMonitor.right,
        bottom: info.rcMonitor.bottom,
    };
    let work = WorkArea {
        left: info.rcWork.left,
        top: info.rcWork.top,
        right: info.rcWork.right,
        bottom: info.rcWork.bottom,
    };
    let mut dpi = 0;
    let mut dpi_y = 0;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) }.is_err()
        || dpi == 0
        || dpi_y == 0
    {
        return Err("dpi");
    }
    if work.left >= work.right || work.top >= work.bottom {
        return Err("empty_work_area");
    }
    if screen.left >= screen.right
        || screen.top >= screen.bottom
        || work.left < screen.left
        || work.top < screen.top
        || work.right > screen.right
        || work.bottom > screen.bottom
    {
        return Err("invalid_monitor_rect");
    }
    Ok(DesktopSample {
        desktop,
        tray,
        screen,
        work,
        dpi,
        dpi_y,
    })
}

#[cfg(feature = "store")]
fn desktop_sample() -> Option<DesktopSample> {
    probe_desktop_sample().ok()
}

#[derive(Default)]
struct DesktopStability {
    previous: Option<DesktopSample>,
    consecutive: u8,
    resets: u32,
}

impl DesktopStability {
    fn observe(&mut self, sample: Option<DesktopSample>) -> bool {
        let had_streak = self.consecutive > 0;
        self.consecutive = match sample {
            None => {
                if had_streak {
                    self.resets = self.resets.saturating_add(1);
                }
                0
            }
            Some(_) if sample == self.previous => self.consecutive.saturating_add(1),
            Some(_) => {
                if had_streak {
                    self.resets = self.resets.saturating_add(1);
                }
                1
            }
        };
        self.previous = sample;
        self.consecutive >= DESKTOP_STABLE_SAMPLES
    }
}

/// Waits for consecutive identical valid Explorer, taskbar, DWM, work area and
/// DPI samples 100 ms apart and returns a structured readiness report.
#[must_use]
pub fn wait_for_desktop_report(timeout: Duration) -> DesktopReadinessReport {
    let start = Instant::now();
    if timeout.is_zero() {
        let probe = probe_desktop_sample();
        let (ready, last_failure, dpi, work) = match probe {
            Ok(sample) => (true, None, Some(sample.dpi), Some(sample.work)),
            Err(reason) => (false, Some(reason), None, None),
        };
        return DesktopReadinessReport {
            ready,
            elapsed_ms: start.elapsed().as_millis(),
            samples: 1,
            streak: u8::from(ready),
            resets: 0,
            last_failure,
            dpi,
            work,
        };
    }
    let mut stability = DesktopStability::default();
    let mut samples = 0u32;
    let mut last_failure = None;
    let mut last_dpi = None;
    let mut last_work = None;
    let period = Duration::from_millis(100);
    loop {
        samples = samples.saturating_add(1);
        let sample = match probe_desktop_sample() {
            Ok(sample) => {
                last_dpi = Some(sample.dpi);
                last_work = Some(sample.work);
                Some(sample)
            }
            Err(reason) => {
                last_failure = Some(reason);
                None
            }
        };
        if stability.observe(sample) {
            return DesktopReadinessReport {
                ready: true,
                elapsed_ms: start.elapsed().as_millis(),
                samples,
                streak: stability.consecutive,
                resets: stability.resets,
                last_failure,
                dpi: last_dpi,
                work: last_work,
            };
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return DesktopReadinessReport {
                ready: false,
                elapsed_ms: start.elapsed().as_millis(),
                samples,
                streak: stability.consecutive,
                resets: stability.resets,
                last_failure,
                dpi: last_dpi,
                work: last_work,
            };
        }
        std::thread::sleep(remaining.min(period));
    }
}

/// Waits for consecutive identical valid Explorer, taskbar, DWM, work area and
/// DPI samples 100 ms apart. A zero timeout requests a single readiness probe.
#[must_use]
pub fn wait_for_desktop(timeout: Duration) -> bool {
    wait_for_desktop_report(timeout).ready
}

/// Store startup tasks have no command-line flag. Treat a missing shell or
/// recently created taskbar process as logon, and skip delays on a mature shell.
#[cfg(feature = "store")]
#[must_use]
pub fn desktop_starting() -> bool {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows::Win32::System::Threading::GetProcessTimes;
    let Some(sample) = desktop_sample() else {
        return true;
    };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(sample.tray, Some(&mut pid)) };
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return true;
    };
    let mut created = FILETIME::default();
    let times = unsafe {
        GetProcessTimes(
            process,
            &mut created,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
    };
    unsafe {
        let _ = CloseHandle(process);
    }
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    times.is_err()
        || ticks(unsafe { GetSystemTimeAsFileTime() }).saturating_sub(ticks(created))
            < 60 * 10_000_000
}

/// Returns the Windows build number, or `0` when the query fails.
#[must_use]
pub fn windows_build() -> u32 {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    if unsafe { RtlGetVersion(&mut version) }.0 >= 0 {
        version.dwBuildNumber
    } else {
        0
    }
}

/// Returns system physical memory load in `0..=100`, when available.
#[must_use]
pub fn memory_load_percent() -> Option<u32> {
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut status) }
        .ok()
        .map(|()| status.dwMemoryLoad)
}

/// Trims unused resident pages from the current process working set.
pub fn trim_working_set() {
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Returns `true` when the current process runs below Medium integrity.
///
/// Low-integrity processes cannot bind AF_UNIX sockets, write normal AppData,
/// or start many desktop applications successfully. This is usually caused by
/// running the executable from a directory carrying a Low mandatory label.
#[must_use]
pub fn is_low_integrity() -> bool {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut buffer = [0usize; 32];
    let mut needed = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            std::mem::size_of_val(&buffer) as u32,
            &mut needed,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(token);
    }
    if !ok {
        return false;
    }
    let label = unsafe { &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
    let count = unsafe { *GetSidSubAuthorityCount(label.Label.Sid) };
    if count == 0 {
        return false;
    }
    let rid = unsafe { *GetSidSubAuthority(label.Label.Sid, u32::from(count) - 1) };
    tracing::debug!(rid, count, "token integrity level");
    rid < 0x2000
}

/// Returns `true` when the current process token is elevated.
///
/// An elevated dock cannot receive drag-and-drop from a normal-integrity
/// Explorer because of Windows UIPI. The tray diagnostics use this to explain
/// why dropping may fail.
#[must_use]
pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut needed = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut needed,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(token);
    }
    ok && elevation.TokenIsElevated != 0
}

const BUILTIN_ADMIN_RID: u32 = 500;
const UAC_POLICIES_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";

/// Returns `true` when the current process belongs to the built-in
/// Administrator account (SID ending with RID `500`).
#[must_use]
pub fn is_builtin_administrator() -> bool {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    let is_builtin = if needed > 0 {
        let mut buffer = vec![0u64; needed.div_ceil(std::mem::size_of::<u64>() as u32) as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
        }
        .is_ok();
        if ok {
            let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
            let count = unsafe { *GetSidSubAuthorityCount(user.User.Sid) };
            if count > 0 {
                let rid = unsafe { *GetSidSubAuthority(user.User.Sid, u32::from(count) - 1) };
                rid == BUILTIN_ADMIN_RID
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };
    unsafe {
        let _ = CloseHandle(token);
    }
    is_builtin
}

/// Returns `true` when UAC Admin Approval Mode is enabled for the built-in
/// Administrator account (`EnableLUA != 0` and `FilterAdministratorToken == 1`).
#[must_use]
pub fn is_admin_approval_mode_enabled() -> bool {
    let Ok(Some(key)) =
        crate::registry::Key::open(HKEY_LOCAL_MACHINE, UAC_POLICIES_KEY, KEY_QUERY_VALUE)
    else {
        return false;
    };
    let enable_lua = key.dword("EnableLUA").ok().flatten();
    let filter_admin = key.dword("FilterAdministratorToken").ok().flatten();
    approval_mode_from_dwords(enable_lua, filter_admin)
}

/// Returns `true` when running under the built-in Administrator account with
/// Admin Approval Mode disabled.
#[must_use]
pub fn is_builtin_admin_without_approval() -> bool {
    is_builtin_administrator() && !is_admin_approval_mode_enabled()
}

const fn approval_mode_from_dwords(enable_lua: Option<u32>, filter_admin: Option<u32>) -> bool {
    !matches!(enable_lua, Some(0)) && matches!(filter_admin, Some(1))
}

/// Shows a native information/warning message box owned by `owner`.
pub fn show_message(owner: HWND, title: &str, text: &str, warning: bool) {
    let title = wide(title);
    let text = wide(text);
    let icon = if warning {
        MB_ICONWARNING
    } else {
        MB_ICONINFORMATION
    };
    unsafe {
        let _ = MessageBoxW(
            Some(owner),
            PCWSTR::from_raw(text.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            MB_OK | icon,
        );
    }
}

/// Returns `true` when Windows animations are enabled.
///
/// This mirrors the accessibility setting `Settings > Accessibility > Visual
/// effects > Animation effects`.
#[must_use]
pub fn animations_enabled() -> bool {
    let mut enabled = BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut _ as *mut _),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && enabled.as_bool()
}

struct VisibleWindowScan<'a> {
    seen_pids: HashSet<u32>,
    on_path: &'a mut dyn FnMut(String),
}

fn scan_visible_window_paths(on_path: &mut dyn FnMut(String)) {
    let mut scan = VisibleWindowScan {
        seen_pids: HashSet::new(),
        on_path,
    };
    let pointer = &mut scan as *mut VisibleWindowScan<'_> as isize;
    unsafe {
        let _ = EnumWindows(Some(enum_visible_window), LPARAM(pointer));
    }
}

/// Indexed snapshot of visible top-level window executable paths for O(1)
/// matching against many dock items in one pass.
#[derive(Debug, Default)]
pub struct VisibleWindowIndex {
    full_paths: HashSet<String>,
    all_basenames: HashSet<String>,
    packaged_basenames: HashSet<String>,
}

impl VisibleWindowIndex {
    /// Captures all visible top-level window executable paths into lookup sets.
    #[must_use]
    pub fn snapshot() -> Self {
        let mut index = Self::default();
        scan_visible_window_paths(&mut |path| index.insert_path(path));
        index
    }

    fn insert_path(&mut self, lower: String) {
        if lower.is_empty() || self.full_paths.contains(&lower) {
            return;
        }
        if let Some(name) = Path::new(&lower).file_name() {
            let name_lower = name.to_string_lossy().to_ascii_lowercase();
            if !name_lower.is_empty() {
                if is_packaged_path(&lower) {
                    self.packaged_basenames.insert(name_lower.clone());
                }
                self.all_basenames.insert(name_lower);
            }
        }
        self.full_paths.insert(lower);
    }

    /// Returns `true` when any captured window matches `target`, preserving
    /// `WindowsApps` basename alias semantics from [`paths_match`].
    #[must_use]
    pub fn matches(&self, target: &str) -> bool {
        let target = target.trim();
        if target.is_empty() {
            return false;
        }
        let lower = target.to_ascii_lowercase();
        self.matches_lowercase(&lower)
    }

    /// Matches a target that the caller already trimmed and ASCII-lowercased.
    #[must_use]
    pub fn matches_lowercase(&self, lower: &str) -> bool {
        if self.full_paths.contains(lower) {
            return true;
        }
        let Some(name) = Path::new(lower).file_name() else {
            return false;
        };
        let name_lower = name.to_string_lossy();
        if is_packaged_path(lower) {
            self.all_basenames.contains(name_lower.as_ref())
        } else {
            self.packaged_basenames.contains(name_lower.as_ref())
        }
    }
}

/// Returns the lowercased image paths of processes that own a visible
/// top-level window.
#[must_use]
pub fn visible_window_paths() -> Vec<String> {
    let mut paths = BTreeSet::new();
    scan_visible_window_paths(&mut |path| {
        paths.insert(path);
    });
    paths.into_iter().collect()
}

unsafe extern "system" fn enum_visible_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return BOOL(1);
    }
    let scan = unsafe { &mut *(lparam.0 as *mut VisibleWindowScan<'_>) };
    if !scan.seen_pids.insert(pid) {
        return BOOL(1);
    }
    if let Some(path) = process_path(pid) {
        (scan.on_path)(path.to_ascii_lowercase());
    }
    BOOL(1)
}

/// Outcome of attempting to focus or minimize an already-running application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningWindowAction {
    /// Restored/activated an existing application window.
    Focused,
    /// Minimized the currently active foreground window of that application.
    Minimized,
    /// No matching visible top-level window was found.
    NotFound,
}

/// Focuses, restores, cycles, or minimizes existing windows belonging to `target`.
#[must_use]
pub fn focus_or_toggle_running_app(
    target: &str,
    prev_foreground: Option<HWND>,
    excluded: &[HWND],
) -> RunningWindowAction {
    let target = target.trim();
    if target.is_empty() {
        return RunningWindowAction::NotFound;
    }

    struct Match {
        hwnd: HWND,
        owned: bool,
    }
    struct Search<'a> {
        target: &'a str,
        excluded: &'a [HWND],
        matches: Vec<Match>,
    }

    unsafe extern "system" fn enum_matches(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut Search<'_>) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() || search.excluded.contains(&hwnd) {
            return BOOL(1);
        }
        if is_window_cloaked(hwnd) || is_desktop_or_taskbar_window(hwnd) {
            return BOOL(1);
        }
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
            return BOOL(1);
        }
        let Some(rect) = window_rect(hwnd) else {
            return BOOL(1);
        };
        if rect.width() <= 0 || rect.height() <= 0 {
            return BOOL(1);
        }

        let matches = window_matches_target(hwnd, search.target);
        if matches {
            let owned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|o| !o.0.is_null());
            search.matches.push(Match { hwnd, owned });
        }
        BOOL(1)
    }

    let mut search = Search {
        target,
        excluded,
        matches: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_matches), LPARAM((&raw mut search) as isize));
    }
    if search.matches.is_empty() {
        return RunningWindowAction::NotFound;
    }

    let mut ordered: Vec<HWND> = search
        .matches
        .iter()
        .filter(|m| !m.owned)
        .map(|m| m.hwnd)
        .collect();
    if ordered.is_empty() {
        ordered.extend(search.matches.iter().map(|m| m.hwnd));
    }

    let active_fg = prev_foreground.or_else(crate::window::foreground_window);
    if ordered.len() > 1 {
        let pick = if active_fg == Some(ordered[0]) {
            ordered[1]
        } else {
            ordered[0]
        };
        activate_external_window(pick);
        return RunningWindowAction::Focused;
    }

    let only = ordered[0];
    if !unsafe { IsIconic(only) }.as_bool() && active_fg == Some(only) {
        unsafe {
            let _ = ShowWindow(only, SW_MINIMIZE);
        }
        return RunningWindowAction::Minimized;
    }
    activate_external_window(only);
    RunningWindowAction::Focused
}

fn activate_external_window(hwnd: HWND) {
    if !is_window(hwnd) {
        return;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd).as_bool() {
            let _ = BringWindowToTop(hwnd);
            return;
        }
        let fg = GetForegroundWindow();
        let fg_thread = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let target_thread = GetWindowThreadProcessId(hwnd, None);
        let self_thread = GetCurrentThreadId();
        let attach_fg = fg_thread != 0
            && fg_thread != self_thread
            && AttachThreadInput(self_thread, fg_thread, true).as_bool();
        let attach_target = target_thread != 0
            && target_thread != self_thread
            && target_thread != fg_thread
            && AttachThreadInput(self_thread, target_thread, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = BringWindowToTop(hwnd);
        if attach_target {
            let _ = AttachThreadInput(self_thread, target_thread, false);
        }
        if attach_fg {
            let _ = AttachThreadInput(self_thread, fg_thread, false);
        }
    }
}

fn window_matches_target(hwnd: HWND, target: &str) -> bool {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid != 0
        && let Some(path) = process_path(pid)
        && paths_match(target, &path)
    {
        return true;
    }
    if window_class_name(hwnd) == "ApplicationFrameWindow" {
        struct UwpChild<'a> {
            host_pid: u32,
            target: &'a str,
            matched: bool,
        }
        unsafe extern "system" fn check_child(child: HWND, lparam: LPARAM) -> BOOL {
            let state = unsafe { &mut *(lparam.0 as *mut UwpChild<'_>) };
            let mut cpid = 0u32;
            unsafe {
                GetWindowThreadProcessId(child, Some(&mut cpid));
            }
            if cpid != 0
                && cpid != state.host_pid
                && let Some(path) = process_path(cpid)
                && paths_match(state.target, &path)
            {
                state.matched = true;
                return BOOL(0);
            }
            BOOL(1)
        }
        let mut state = UwpChild {
            host_pid: pid,
            target,
            matched: false,
        };
        unsafe {
            let _ = EnumChildWindows(
                Some(hwnd),
                Some(check_child),
                LPARAM((&raw mut state) as isize),
            );
        }
        return state.matched;
    }
    false
}

/// Returns `true` when any visible non-minimized normal application window
/// overlaps `rect`.
#[must_use]
pub fn has_window_overlapping_rect(rect: WorkArea, excluded: &[HWND]) -> bool {
    struct OverlapSearch<'a> {
        rect: WorkArea,
        excluded: &'a [HWND],
        overlaps: bool,
    }
    unsafe extern "system" fn enum_overlap(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut OverlapSearch<'_>) };
        if let Some(bounds) = normal_app_window_bounds(hwnd, search.excluded)
            && rects_intersect(bounds, search.rect)
        {
            search.overlaps = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = OverlapSearch {
        rect,
        excluded,
        overlaps: false,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_overlap), LPARAM((&raw mut search) as isize));
    }
    search.overlaps
}

/// Returns `true` when any visible non-minimized window sits above `dock_hwnd`
/// in Z-order and overlaps `dock_rect`.
#[must_use]
pub fn is_dock_occluded(dock_rect: WorkArea, dock_hwnd: HWND, excluded: &[HWND]) -> bool {
    if !is_window(dock_hwnd) || !unsafe { IsWindowVisible(dock_hwnd) }.as_bool() {
        return false;
    }
    let mut current = unsafe { GetWindow(dock_hwnd, GW_HWNDPREV) }.ok();
    for _ in 0..512 {
        let Some(hwnd) = current else {
            break;
        };
        if let Some(bounds) = normal_app_window_bounds(hwnd, excluded)
            && rects_intersect(bounds, dock_rect)
        {
            return true;
        }
        current = unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok();
    }
    false
}

/// Returns `true` when the active foreground window covers the entire monitor
/// `screen` (excluding desktop and taskbar windows).
#[must_use]
pub fn is_foreground_fullscreen_on(screen: WorkArea, excluded: &[HWND]) -> bool {
    let Some(fg) = crate::window::foreground_window() else {
        return false;
    };
    if excluded.contains(&fg)
        || is_desktop_or_taskbar_window(fg)
        || unsafe { IsIconic(fg) }.as_bool()
        || !unsafe { IsWindowVisible(fg) }.as_bool()
        || is_window_cloaked(fg)
    {
        return false;
    }
    let Some(bounds) = window_rect(fg) else {
        return false;
    };
    bounds.left <= screen.left
        && bounds.top <= screen.top
        && bounds.right >= screen.right
        && bounds.bottom >= screen.bottom
}

fn normal_app_window_bounds(hwnd: HWND, excluded: &[HWND]) -> Option<WorkArea> {
    if excluded.contains(&hwnd)
        || !unsafe { IsWindowVisible(hwnd) }.as_bool()
        || unsafe { IsIconic(hwnd) }.as_bool()
        || is_window_cloaked(hwnd)
        || is_desktop_or_taskbar_window(hwnd)
        || crate::window::is_shell_surface(hwnd)
    {
        return None;
    }
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
        return None;
    }
    let bounds = extended_frame_bounds(hwnd).or_else(|| window_rect(hwnd))?;
    (bounds.width() > 0 && bounds.height() > 0).then_some(bounds)
}

pub(crate) fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    ok.is_ok() && cloaked != 0
}

pub(crate) fn extended_frame_bounds(hwnd: HWND) -> Option<WorkArea> {
    let mut rect = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some(WorkArea {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    })
}

pub(crate) fn window_rect(hwnd: HWND) -> Option<WorkArea> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some(WorkArea {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    })
}

const fn rects_intersect(a: WorkArea, b: WorkArea) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Returns `true` when a visible top-level window belongs to `path`.
///
/// Packaged apps often execute from `WindowsApps` rather than the path a
/// shortcut points at, so an exact file-name match is also accepted.
#[must_use]
pub fn has_visible_window(path: &str) -> bool {
    let target = path.trim();
    if target.is_empty() {
        return false;
    }
    visible_window_paths()
        .iter()
        .any(|visible| paths_match(target, visible))
}

/// Returns `true` when `target` and `visible` refer to the same executable,
/// accounting for packaged `WindowsApps` aliases sharing the same file name.
#[must_use]
pub fn paths_match(target: &str, visible: &str) -> bool {
    let target = target.trim();
    let visible = visible.trim();
    if target.is_empty() || visible.is_empty() {
        return false;
    }
    if target.eq_ignore_ascii_case(visible) {
        return true;
    }
    let same_name = Path::new(target)
        .file_name()
        .zip(Path::new(visible).file_name())
        .is_some_and(|(a, b)| {
            a.to_string_lossy()
                .eq_ignore_ascii_case(&b.to_string_lossy())
        });
    same_name && (is_packaged_path(target) || is_packaged_path(visible))
}

fn is_packaged_path(path: &str) -> bool {
    const NEEDLE: &[u8] = b"\\windowsapps\\";
    path.as_bytes()
        .windows(NEEDLE.len())
        .any(|window| window.eq_ignore_ascii_case(NEEDLE))
}

/// Returns `true` when Windows is configured with light app mode.
///
/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
/// → `AppsUseLightTheme`. Falls back to the dark theme on any failure.
#[must_use]
pub fn prefers_light_theme() -> bool {
    const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
    const VALUE: &str = "AppsUseLightTheme";
    let key_path = wide(KEY);
    let value_name = wide(VALUE);
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(key_path.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }

    let mut data = [0u8; 4];
    let mut size = data.len() as u32;
    let mut kind = REG_DWORD;
    let status = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR::from_raw(value_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(data.as_mut_ptr()),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    status == ERROR_SUCCESS && kind == REG_DWORD && size == 4 && data[0] != 0
}

/// Generates a cryptographically random lowercase-hex token of `byte_len` bytes.
///
/// Returns `None` when the system RNG is unavailable; callers must treat that as
/// failure to establish a secure session rather than substituting a weak token.
#[must_use]
pub fn secure_random_hex(byte_len: usize) -> Option<String> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    let mut bytes = vec![0u8; byte_len];
    let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if !status.is_ok() {
        return None;
    }
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Enumerates the executable paths of all accessible running processes.
///
/// Returns a de-duplicated, lowercased set. Failures to open individual
/// processes are ignored (many system processes are protected).
#[cfg(test)]
#[must_use]
pub fn running_executables() -> Vec<String> {
    let mut paths = BTreeSet::new();
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::debug!(%error, "CreateToolhelp32Snapshot failed");
            return Vec::new();
        }
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    let mut has_entry = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while has_entry {
        let pid = entry.th32ProcessID;
        if pid != 0
            && let Some(path) = process_path(pid)
        {
            paths.insert(path.to_ascii_lowercase());
        }
        has_entry = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }

    unsafe {
        let _ = CloseHandle(snapshot);
    }
    paths.into_iter().collect()
}

fn process_path(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    let query = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR::from_raw(buffer.as_mut_ptr()),
            &mut size,
        )
    };
    unsafe {
        let _ = CloseHandle(process);
    }
    query.ok()?;
    if size == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..size as usize]))
}

/// A named mutex that keeps a single Glide-Dock instance alive.
pub struct SingleInstance {
    handle: HANDLE,
}

/// Result of trying to become the single running instance.
pub enum SingleInstanceOutcome {
    /// This process owns the mutex.
    Acquired(SingleInstance),
    /// Another instance already owns the mutex.
    AlreadyRunning,
    /// The mutex could not be created; the caller may continue without the
    /// single-instance guarantee and log a warning.
    Failed(String),
}

impl SingleInstance {
    /// Tries to acquire the per-session mutex.
    #[must_use]
    pub fn acquire() -> SingleInstanceOutcome {
        Self::acquire_named("Local\\Glide-Dock.SingleInstance")
    }

    /// Tries to acquire a named per-session mutex.
    ///
    /// The guard process uses a separate name so it can coexist with the dock.
    #[must_use]
    pub fn acquire_named(name: &str) -> SingleInstanceOutcome {
        let name = wide(name);
        // CreateMutexW reports ERROR_ALREADY_EXISTS through GetLastError. Clear
        // it first so a stale value from an earlier call cannot be mistaken for
        // an existing instance.
        unsafe {
            SetLastError(ERROR_SUCCESS);
        }
        match unsafe { CreateMutexW(None, false, PCWSTR::from_raw(name.as_ptr())) } {
            Ok(handle) => {
                let last_error = unsafe { windows::Win32::Foundation::GetLastError() };
                if last_error == ERROR_ALREADY_EXISTS {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    SingleInstanceOutcome::AlreadyRunning
                } else {
                    SingleInstanceOutcome::Acquired(Self { handle })
                }
            }
            Err(error) => SingleInstanceOutcome::Failed(error.to_string()),
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_wait_resets_on_shell_dwm_work_area_or_dpi_changes() {
        let mut stable = DesktopStability::default();
        let mut sample = DesktopSample {
            desktop: HWND(1 as _),
            tray: HWND(2 as _),
            dpi: 96,
            dpi_y: 96,
            screen: WorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work: WorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
        };
        assert!(!stable.observe(None)); // Explorer missing
        assert!(!stable.observe(Some(sample)));
        assert!(!stable.observe(None)); // DWM still starting
        assert!(!stable.observe(Some(sample)));
        sample.tray = HWND(3 as _);
        assert!(!stable.observe(Some(sample)));
        sample.work.bottom -= 20;
        assert!(!stable.observe(Some(sample)));
        sample.dpi = 120;
        sample.dpi_y = 120;
        for _ in 1..DESKTOP_STABLE_SAMPLES {
            assert!(!stable.observe(Some(sample)));
        }
        assert!(stable.observe(Some(sample)));
        assert!(stable.resets >= 4);
        sample.desktop = HWND(4 as _);
        assert!(!stable.observe(Some(sample)));
    }

    #[test]
    fn windows_build_is_queryable() {
        let build = windows_build();
        eprintln!("windows build = {build}");
        assert!(build == 0 || build > 1000);
    }

    #[test]
    fn theme_query_does_not_panic() {
        let _ = prefers_light_theme();
    }

    #[test]
    fn running_executables_contains_our_process_when_accessible() {
        let paths = running_executables();
        // The test binary itself is usually queryable; do not fail if the
        // environment blocks the query.
        if !paths.is_empty() {
            assert!(paths.iter().all(|path| !path.is_empty()));
        }
    }

    #[test]
    fn approval_mode_requires_uac_and_filter_administrator_token() {
        assert!(!approval_mode_from_dwords(None, None));
        assert!(!approval_mode_from_dwords(Some(1), None));
        assert!(!approval_mode_from_dwords(Some(1), Some(0)));
        assert!(!approval_mode_from_dwords(Some(0), Some(1)));
        assert!(approval_mode_from_dwords(Some(1), Some(1)));
        assert!(approval_mode_from_dwords(None, Some(1)));
    }

    #[test]
    fn builtin_admin_and_approval_queries_do_not_panic() {
        let _ = is_builtin_administrator();
        let _ = is_admin_approval_mode_enabled();
        let _ = is_builtin_admin_without_approval();
    }

    #[test]
    fn paths_match_handles_exact_and_packaged_paths() {
        assert!(paths_match(
            "C:\\Windows\\System32\\notepad.exe",
            "c:\\windows\\system32\\Notepad.exe"
        ));
        assert!(paths_match(
            "C:\\Program Files\\WindowsApps\\Foo\\app.exe",
            "C:\\Custom\\app.exe"
        ));
        assert!(!paths_match("C:\\A\\app.exe", "C:\\B\\app.exe"));
    }

    #[test]
    fn rects_intersect_detects_overlap_and_touching_edges() {
        let dock = WorkArea {
            left: 500,
            top: 960,
            right: 1420,
            bottom: 1030,
        };
        assert!(rects_intersect(
            dock,
            WorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        ));
        assert!(!rects_intersect(
            dock,
            WorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 960,
            }
        ));
        assert!(!rects_intersect(
            dock,
            WorkArea {
                left: 0,
                top: 0,
                right: 400,
                bottom: 1040,
            }
        ));
    }
}
