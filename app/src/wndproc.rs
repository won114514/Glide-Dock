//! Window procedure entry point. All real work is delegated to [`DockApp`].

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};

use dock_platform_windows::{WM_APP_GLASS_Z_DRIFT, WM_APP_WALLPAPER_READY, WM_ICON_READY, wide};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, PostMessageW, RegisterWindowMessageW,
    SPI_SETWORKAREA, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NULL, WM_PAINT, WM_SETTINGCHANGE,
    WM_WINDOWPOSCHANGED,
};
use windows::core::PCWSTR;

use crate::app::{DockApp, WM_APP_RUNNING_READY};

const WM_DWMCOMPOSITIONCHANGED: u32 = 0x031E;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

pub(crate) struct DockWindowState {
    pub(crate) app: RefCell<DockApp>,
    hwnd: HWND,
    taskbar_created_msg: u32,
    display_changed: Cell<bool>,
    dwm_changed: Cell<bool>,
    taskbar_created: Cell<bool>,
    z_drift_pending: Cell<bool>,
    paint_recovery_pending: Cell<bool>,
    icons_pending: Cell<bool>,
    running_pending: Cell<bool>,
    wallpaper_pending: Cell<bool>,
    diagnostics_pending: Cell<bool>,
    icon_manage_pending: Cell<bool>,
    icon_picked_pending: Cell<bool>,
    setting_changed: Cell<bool>,
    power_resumed: Cell<bool>,
}

impl DockWindowState {
    pub(crate) fn new(hwnd: HWND, app: DockApp) -> Self {
        let name = wide("TaskbarCreated");
        let taskbar_created_msg =
            unsafe { RegisterWindowMessageW(PCWSTR::from_raw(name.as_ptr())) };
        Self {
            app: RefCell::new(app),
            hwnd,
            taskbar_created_msg,
            display_changed: Cell::new(false),
            dwm_changed: Cell::new(false),
            taskbar_created: Cell::new(false),
            z_drift_pending: Cell::new(false),
            paint_recovery_pending: Cell::new(false),
            icons_pending: Cell::new(false),
            running_pending: Cell::new(false),
            wallpaper_pending: Cell::new(false),
            diagnostics_pending: Cell::new(false),
            icon_manage_pending: Cell::new(false),
            icon_picked_pending: Cell::new(false),
            setting_changed: Cell::new(false),
            power_resumed: Cell::new(false),
        }
    }

    fn wake(&self) {
        let _ = unsafe { PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
    }

    fn queue_flag(&self, flag: &Cell<bool>) {
        if !flag.replace(true) {
            // Sent messages can arrive while GetMessage is waiting for a
            // queued message. Post a wake so the outer loop runs again.
            self.wake();
        }
    }

    pub(crate) fn drain_deferred_events(&self) {
        let display = self.display_changed.take();
        let dwm = self.dwm_changed.take();
        let taskbar = self.taskbar_created.take();
        let z_drift = self.z_drift_pending.take();
        let paint_recovery = self.paint_recovery_pending.take();
        let setting = self.setting_changed.take();
        let resumed = self.power_resumed.take();
        let icons = self.icons_pending.take();
        let running = self.running_pending.take();
        let wallpaper = self.wallpaper_pending.take();
        let diagnostics = self.diagnostics_pending.take();
        let icon_manage = self.icon_manage_pending.take();
        let icon_picked = self.icon_picked_pending.take();
        if !(display
            || dwm
            || taskbar
            || z_drift
            || paint_recovery
            || setting
            || resumed
            || icons
            || running
            || wallpaper
            || diagnostics
            || icon_manage
            || icon_picked)
        {
            return;
        }
        let mut app = self.app.borrow_mut();
        if icons {
            app.on_icons_ready();
        }
        if icon_picked {
            app.on_icon_picked();
        }
        if icon_manage {
            app.on_icon_manage_updated();
        }
        if running {
            app.on_running_ready();
        }
        if diagnostics {
            app.on_diagnostics_ready();
        }
        if wallpaper {
            app.on_wallpaper_ready();
        }
        if taskbar {
            app.on_taskbar_created();
        }
        if dwm {
            app.on_dwm_changed();
        }
        if resumed {
            app.on_power_resumed();
        }
        if display {
            app.on_display_changed();
        }
        if setting {
            app.on_setting_changed();
        }
        if paint_recovery {
            app.on_deferred_paint_recovery();
        }
        if z_drift {
            app.on_deferred_z_drift();
        }
    }
}

/// Window procedure shared by the Dock and its tray menu.
pub unsafe extern "system" fn dock_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const DockWindowState;
    if pointer.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let window = unsafe { &*pointer };
    if hwnd == window.hwnd {
        if msg == WM_APP_RUNNING_READY {
            // The worker only posts messages. Drain after the outer message
            // loop regains control, including after a nested modal dispatch.
            window.running_pending.set(true);
            return LRESULT(0);
        }
        // Record shell, display, composition and power events outside the app
        // borrow so synchronous Win32 broadcasts during SetWindowPos/DwmFlush
        // or Shell_NotifyIconW are never dropped.
        if matches!(msg, WM_DPICHANGED | WM_DISPLAYCHANGE)
            || (msg == WM_SETTINGCHANGE && wparam.0 == SPI_SETWORKAREA.0 as usize)
        {
            window.queue_flag(&window.display_changed);
            return LRESULT(0);
        }
        if msg == WM_DWMCOMPOSITIONCHANGED {
            window.queue_flag(&window.dwm_changed);
            return LRESULT(0);
        }
        if window.taskbar_created_msg != 0 && msg == window.taskbar_created_msg {
            window.queue_flag(&window.taskbar_created);
            return LRESULT(0);
        }
        if msg == WM_POWERBROADCAST
            && matches!(wparam.0, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND)
        {
            window.queue_flag(&window.power_resumed);
            return LRESULT(1);
        }
    }

    let Ok(mut app) = window.app.try_borrow_mut() else {
        if hwnd == window.hwnd {
            match msg {
                // Nested modal loops can consume the only wake for a batch.
                WM_ICON_READY => window.queue_flag(&window.icons_pending),
                crate::app::WM_APP_DIAGNOSTICS => window.queue_flag(&window.diagnostics_pending),
                crate::app::WM_APP_ICON_MANAGE => window.queue_flag(&window.icon_manage_pending),
                crate::app::WM_APP_ICON_PICKED => window.queue_flag(&window.icon_picked_pending),
                WM_APP_WALLPAPER_READY => window.queue_flag(&window.wallpaper_pending),
                WM_WINDOWPOSCHANGED | WM_APP_GLASS_Z_DRIFT => {
                    window.queue_flag(&window.z_drift_pending);
                }
                WM_PAINT => {
                    window.queue_flag(&window.paint_recovery_pending);
                }
                WM_SETTINGCHANGE => {
                    window.queue_flag(&window.setting_changed);
                }
                _ => {}
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        app.handle_message(hwnd, msg, wparam, lparam)
    }));
    match outcome {
        Ok(result) => result,
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            tracing::error!(%message, "panic in window procedure");
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}
