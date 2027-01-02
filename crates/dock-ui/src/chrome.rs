//! Win32 icon, per-monitor DPI and DWM integration.
use crate::{
    assets::glyph,
    theme::{CAPTION_BUTTON_HEIGHT, CAPTION_BUTTON_WIDTH, CAPTION_CLOSE_HOVER, Theme},
};
use dock_platform_windows as win;
use gpui::{Div, Role, Stateful, WindowControlArea, div, prelude::*, px, rgb, white};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

pub fn caption_button(
    t: Theme,
    name: &'static str,
    icon: &'static str,
    area: WindowControlArea,
    enabled: bool,
) -> Stateful<Div> {
    let button = div()
        .id(icon)
        .role(Role::Button)
        .aria_label(name)
        .flex()
        .flex_shrink_0()
        .self_start()
        .items_center()
        .justify_center()
        .w(px(CAPTION_BUTTON_WIDTH))
        .h(px(CAPTION_BUTTON_HEIGHT));
    let symbol = glyph(icon, 16., t.fg);
    if !enabled {
        return button.opacity(0.30).child(symbol);
    }
    let button = button.window_control_area(area);
    if area == WindowControlArea::Close {
        // An SVG has its own paint color. Follow the whole button's hover
        // region, including the space around the glyph.
        button
            .group("caption-close")
            .hover(|s| s.bg(rgb(CAPTION_CLOSE_HOVER)))
            .child(symbol.group_hover("caption-close", |s| s.text_color(white())))
    } else {
        button.hover(move |s| s.bg(t.hover)).child(symbol)
    }
}

pub fn hwnd(window: &gpui::Window) -> HWND {
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        return HWND(handle.hwnd.get() as *mut _);
    }
    HWND::default()
}

#[derive(Default)]
pub struct Chrome {
    last: Option<(bool, u32, bool, (i32, i32))>,
}
impl Chrome {
    pub fn sync(&mut self, window: &gpui::Window, dark: bool) {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::{ICON_BIG, ICON_SMALL, SendMessageW, WM_SETICON},
        };
        let hwnd = hwnd(window);
        if hwnd.0.is_null() || win::is_window_iconic(hwnd) {
            return;
        }
        let Some(size) = win::window_outer_size(hwnd) else {
            return;
        };
        let dpi = win::window_dpi(hwnd);
        let maximized = win::is_window_maximized(hwnd);
        let next = (dark, dpi, maximized, size);
        if self.last == Some(next) {
            return;
        }
        if self.last.is_none_or(|old| old.1 != dpi) {
            let (small, big) = window_icons(hwnd);
            for (kind, icon) in [(ICON_SMALL, small), (ICON_BIG, big)] {
                if icon != 0 {
                    // SAFETY: the window belongs to this UI thread. The icon cache owns both handles.
                    unsafe {
                        SendMessageW(
                            hwnd,
                            WM_SETICON,
                            Some(WPARAM(kind as usize)),
                            Some(LPARAM(icon)),
                        );
                    }
                }
            }
        }
        self.last = Some(next);
        let dwm = win::apply_dwm_window_chrome(hwnd, !maximized, dark, false);
        if !dwm || !win::dwm_rounded_corners_available() {
            if maximized {
                win::clear_window_region(hwnd)
            } else {
                win::set_rounded_window_region(
                    hwnd,
                    size.0,
                    size.1,
                    (8. * dpi as f32 / 96.).round() as i32,
                );
            }
        }
    }
}

fn window_icons(hwnd: HWND) -> (isize, isize) {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON};
    static CACHE: OnceLock<Mutex<HashMap<u32, (isize, isize)>>> = OnceLock::new();
    let dpi = {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 { 96 } else { dpi }
    };
    let cache = CACHE.get_or_init(Default::default);
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(entry) = guard.get(&dpi) {
        return *entry;
    }
    let small = unsafe {
        (
            GetSystemMetricsForDpi(SM_CXSMICON, dpi),
            GetSystemMetricsForDpi(SM_CYSMICON, dpi),
        )
    };
    let large = unsafe {
        (
            GetSystemMetricsForDpi(SM_CXICON, dpi),
            GetSystemMetricsForDpi(SM_CYICON, dpi),
        )
    };
    let entry = (
        embedded_icon(small.0, small.1),
        embedded_icon(large.0, large.1),
    );
    if entry != (0, 0) {
        guard.insert(dpi, entry);
    }
    entry
}

/// Loads one size of the icon group embedded in this executable. When the icon
/// group has no frame that exact size, the system picks the closest one.
fn embedded_icon(width: i32, height: i32) -> isize {
    dock_platform_windows::icons::load_icon_resource(width, height)
        .or_else(|| dock_platform_windows::icons::load_icon_resource(0, 0))
        .map(|icon| icon.0 as isize)
        .unwrap_or(0)
}
