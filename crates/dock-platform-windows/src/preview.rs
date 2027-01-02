//! Live DWM previews over synthetic backgrounds and shortcut discovery.
//!
//! Used by `glide-dock --render-preview` to drive real Win32 / DirectComposition /
//! `HostBackdropBrush` windows and fall back gracefully when no interactive
//! desktop session is available.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmFlush,
    DwmIsCompositionEnabled, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetDC, HBITMAP, HDC, HGDIOBJ, InvalidateRect,
    PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, UpdateWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetWindowLongPtrW, HWND_TOPMOST, MA_NOACTIVATE, MSG, PM_REMOVE, PeekMessageW, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_PAINT, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR};

use dock_core::models::BackgroundStyle;

use crate::com::ComGuard;
use crate::error::{PlatformError, Result};
use crate::glass::{GlassBackdrop, GlassSpec};
use crate::monitor::{WorkArea, primary_work_area};
use crate::shell::expand_environment;
use crate::surface::LayeredSurface;
use crate::window::{create_layered_popup, register_class, wide};

const BACKDROP_WINDOW_CLASS: &str = "Glide-Dock.PreviewBackdrop";
const DOCK_PREVIEW_CLASS: &str = "Glide-Dock.PreviewDock";
const MENU_PREVIEW_CLASS: &str = "Glide-Dock.PreviewMenu";

static CLASSES_REGISTERED: OnceLock<std::result::Result<isize, String>> = OnceLock::new();

/// Raw RGBA pixel buffer (`width * height * 4` bytes, top-down).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Top-down RGBA bytes (`[r, g, b, a]`).
    pub rgba: Vec<u8>,
}

/// Discovered desktop/Start Menu/Taskbar shortcut candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutCandidate {
    /// Display name derived from the `.lnk` file stem.
    pub display_name: String,
    /// Full path to the `.lnk` file.
    pub shortcut_path: PathBuf,
}

/// Configuration for a glass backdrop rectangle inside [`LivePreviewStage`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageGlassSpec {
    /// Match the production liquid material preferences.
    pub live: bool,
    /// Apply the compositor's two-mask lens.
    pub precise: bool,
    /// Backdrop X offset relative to the stage top-left corner.
    pub x: i32,
    /// Backdrop Y offset relative to the stage top-left corner.
    pub y: i32,
    /// Backdrop width in physical pixels.
    pub width: u32,
    /// Backdrop height in physical pixels.
    pub height: u32,
    /// Rounded capsule radius in physical pixels.
    pub radius: f32,
    /// Active native backdrop material style (`Frosted`, `Crystal`, or `LiquidGlass`).
    pub style: BackgroundStyle,
    /// Active dark/light theme flag.
    pub dark: bool,
    /// Configured dock background opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Preview/monitor DPI scale factor (`1.0` = 96 DPI).
    pub scale: f32,
}

/// Optional context menu overlay frame positioned over [`LivePreviewStage`].
#[derive(Debug, Clone, Copy)]
pub struct StageMenuOverlay<'a> {
    /// Menu X offset relative to the stage top-left corner.
    pub x: i32,
    /// Menu Y offset relative to the stage top-left corner.
    pub y: i32,
    /// Menu surface width in physical pixels.
    pub width: u32,
    /// Menu surface height in physical pixels.
    pub height: u32,
    /// Premultiplied RGBA bytes (`width * height * 4`).
    pub rgba: &'a [u8],
}

/// Layout parameters for arranging a single live-DWM preview frame.
#[derive(Debug, Clone, Copy)]
pub struct StageArrangeSpec<'a> {
    /// Preview canvas width in physical pixels.
    pub canvas_width: u32,
    /// Preview canvas height in physical pixels.
    pub canvas_height: u32,
    /// Opaque RGBA test background bytes (`canvas_width * canvas_height * 4`).
    pub background_rgba: &'a [u8],
    /// Dock window X offset relative to the stage top-left corner.
    pub dock_x: i32,
    /// Dock window Y offset relative to the stage top-left corner.
    pub dock_y: i32,
    /// Dock window width in physical pixels.
    pub dock_width: u32,
    /// Dock window height in physical pixels.
    pub dock_height: u32,
    /// Native DWM glass backdrop spec (`None` when native backdrop is not active).
    pub glass: Option<StageGlassSpec>,
    /// Optional floating context menu layered window.
    pub menu: Option<StageMenuOverlay<'a>>,
}

/// Enumerates `.lnk` shortcuts from Taskbar Pinned, Start Menu, and Desktop folders.
#[must_use]
pub fn enumerate_shortcut_candidates() -> Vec<ShortcutCandidate> {
    let raw_roots = [
        "%APPDATA%\\Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar",
        "%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs",
        "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs",
        "%USERPROFILE%\\Desktop",
        "C:\\Users\\Public\\Desktop",
    ];
    let mut results = Vec::new();
    let mut seen = BTreeSet::new();
    for raw_root in raw_roots {
        let expanded = expand_environment(raw_root);
        let root = Path::new(&expanded);
        if root.is_dir() {
            collect_lnk_recursive(root, 0, &mut seen, &mut results);
        }
    }
    results
}

fn collect_lnk_recursive(
    dir: &Path,
    depth: usize,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<ShortcutCandidate>,
) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_lnk_recursive(&path, depth + 1, seen, out);
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }
        let key = path.to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let display_name = stem.trim().to_string();
        if !display_name.is_empty() {
            out.push(ShortcutCandidate {
                display_name,
                shortcut_path: path,
            });
        }
    }
}

/// Coordinates a persistent real Win32 + DWM `HostBackdropBrush` window stack
/// for capturing true live-rendered preview frames without flickering 20+ windows.
pub struct LivePreviewStage {
    _com: ComGuard,
    backdrop_hwnd: HWND,
    backdrop_state: *mut BackdropPaintState,
    dock_hwnd: HWND,
    menu_hwnd: HWND,
    menu_surface: LayeredSurface,
    glass: Option<GlassBackdrop>,
    glass_spec: Option<GlassSpec>,
    refraction: (bool, bool),
    work_area: WorkArea,
    stage_origin: (i32, i32),
    stage_size: (u32, u32),
    settled_once: bool,
}

impl LivePreviewStage {
    /// Creates the reusable live DWM stage on the current interactive desktop.
    pub fn new() -> Result<Self> {
        if crate::system::is_low_integrity() {
            return Err(PlatformError::Window(
                "live preview stage cannot capture topmost DWM windows at Low integrity"
                    .to_string(),
            ));
        }
        if !unsafe { DwmIsCompositionEnabled() }
            .map(BOOL::as_bool)
            .unwrap_or(false)
        {
            return Err(PlatformError::Window(
                "DWM composition is disabled; cannot run live preview stage".to_string(),
            ));
        }

        let com = ComGuard::sta();
        let instance = ensure_preview_classes()?;
        let work_area = primary_work_area();

        let backdrop_state = Box::into_raw(Box::new(BackdropPaintState::new()?));
        let backdrop_hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST,
                PCWSTR::from_raw(wide(BACKDROP_WINDOW_CLASS).as_ptr()),
                PCWSTR::from_raw(wide("Glide-Dock Preview Backdrop").as_ptr()),
                WS_POPUP,
                work_area.left,
                work_area.top,
                16,
                16,
                None,
                None,
                Some(instance),
                None,
            )
        } {
            Ok(hwnd) => hwnd,
            Err(error) => {
                unsafe { drop(Box::from_raw(backdrop_state)) };
                return Err(PlatformError::win32(&error));
            }
        };
        unsafe {
            SetWindowLongPtrW(backdrop_hwnd, GWLP_USERDATA, backdrop_state as isize);
        }
        configure_preview_window(backdrop_hwnd);

        let dock_hwnd = match create_layered_popup(
            instance,
            DOCK_PREVIEW_CLASS,
            "Glide-Dock Preview Dock",
            64,
            64,
        ) {
            Ok(hwnd) => hwnd,
            Err(error) => {
                unsafe {
                    SetWindowLongPtrW(backdrop_hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(backdrop_hwnd);
                    drop(Box::from_raw(backdrop_state));
                }
                return Err(error);
            }
        };
        configure_preview_window(dock_hwnd);

        let menu_hwnd = match create_layered_popup(
            instance,
            MENU_PREVIEW_CLASS,
            "Glide-Dock Preview Menu",
            64,
            64,
        ) {
            Ok(hwnd) => hwnd,
            Err(error) => {
                unsafe {
                    let _ = DestroyWindow(dock_hwnd);
                    SetWindowLongPtrW(backdrop_hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(backdrop_hwnd);
                    drop(Box::from_raw(backdrop_state));
                }
                return Err(error);
            }
        };
        configure_preview_window(menu_hwnd);

        let menu_surface = match LayeredSurface::new(menu_hwnd) {
            Ok(surface) => surface,
            Err(error) => {
                unsafe {
                    let _ = DestroyWindow(menu_hwnd);
                    let _ = DestroyWindow(dock_hwnd);
                    SetWindowLongPtrW(backdrop_hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(backdrop_hwnd);
                    drop(Box::from_raw(backdrop_state));
                }
                return Err(error);
            }
        };

        Ok(Self {
            _com: com,
            backdrop_hwnd,
            backdrop_state,
            dock_hwnd,
            menu_hwnd,
            menu_surface,
            glass: None,
            glass_spec: None,
            refraction: (false, false),
            work_area,
            stage_origin: (work_area.left, work_area.top),
            stage_size: (0, 0),
            settled_once: false,
        })
    }

    /// Returns the primary monitor work-area pixel dimensions `(width, height)`.
    #[must_use]
    pub fn max_capture_size(&self) -> (u32, u32) {
        (
            self.work_area.width().max(1) as u32,
            self.work_area.height().max(1) as u32,
        )
    }

    /// Returns `true` when `width x height` fits comfortably within the work area.
    #[must_use]
    pub fn fits_canvas(&self, width: u32, height: u32) -> bool {
        let (max_w, max_h) = self.max_capture_size();
        width <= max_w && height <= max_h
    }

    /// Returns the live Dock `HWND` bound to [`crate::presenter::DockPresenter`].
    #[must_use]
    pub fn dock_hwnd(&self) -> HWND {
        self.dock_hwnd
    }

    /// Positions the test background, Dock and optional menu. The background
    /// target follows the backend that actually presents the Dock frame.
    pub fn prepare_stage(&mut self, spec: StageArrangeSpec<'_>) -> Result<()> {
        if !self.fits_canvas(spec.canvas_width, spec.canvas_height) {
            return Err(PlatformError::Window(format!(
                "preview canvas {}x{} exceeds work area {}x{}",
                spec.canvas_width,
                spec.canvas_height,
                self.work_area.width(),
                self.work_area.height()
            )));
        }

        let cap_x = self.work_area.left + (self.work_area.width() - spec.canvas_width as i32) / 2;
        let cap_y = self.work_area.top + (self.work_area.height() - spec.canvas_height as i32) / 2;
        self.stage_origin = (cap_x, cap_y);
        self.stage_size = (spec.canvas_width, spec.canvas_height);

        unsafe { &mut *self.backdrop_state }.set_rgba(
            spec.canvas_width,
            spec.canvas_height,
            spec.background_rgba,
        )?;

        let dock_abs_x = cap_x + spec.dock_x;
        let dock_abs_y = cap_y + spec.dock_y;

        // Place backdrop -> glass -> dock -> menu strictly back-to-front with
        // HWND_TOPMOST so every stage window enters the topmost band and
        // HostBackdropBrush samples only backdrop_hwnd.
        unsafe {
            SetWindowPos(
                self.backdrop_hwnd,
                Some(HWND_TOPMOST),
                cap_x,
                cap_y,
                spec.canvas_width as i32,
                spec.canvas_height as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .map_err(|error| PlatformError::Window(error.to_string()))?;
        }

        // The presenter may fall back to the CPU during submission. Resolve
        // the host after that decision and after positioning the main window.
        self.refraction = spec.glass.map_or((false, false), |g| (g.live, g.precise));
        self.glass_spec = spec.glass.map(|glass| GlassSpec {
            x: cap_x + glass.x,
            y: cap_y + glass.y,
            width: glass.width,
            height: glass.height,
            radius: glass.radius,
            style: glass.style,
            dark: glass.dark,
            opacity: glass.opacity,
            dpi_scale: glass.scale,
            clip_bottom_px: None,
        });

        unsafe {
            SetWindowPos(
                self.dock_hwnd,
                Some(HWND_TOPMOST),
                dock_abs_x,
                dock_abs_y,
                spec.dock_width.max(1) as i32,
                spec.dock_height.max(1) as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .map_err(|error| PlatformError::Window(error.to_string()))?;
        }

        if let Some(menu) = spec.menu {
            self.menu_surface
                .present(menu.width, menu.height, menu.rgba)?;
            let menu_abs_x = cap_x + menu.x;
            let menu_abs_y = cap_y + menu.y;
            unsafe {
                SetWindowPos(
                    self.menu_hwnd,
                    Some(HWND_TOPMOST),
                    menu_abs_x,
                    menu_abs_y,
                    menu.width.max(1) as i32,
                    menu.height.max(1) as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
                .map_err(|error| PlatformError::Window(error.to_string()))?;
            }
        } else {
            unsafe {
                let _ = ShowWindow(self.menu_hwnd, SW_HIDE);
            }
        }

        unsafe {
            let _ = InvalidateRect(Some(self.backdrop_hwnd), None, false);
            let _ = UpdateWindow(self.backdrop_hwnd);
        }
        pump_ui_messages();
        Ok(())
    }

    fn update_glass(&mut self, gpu: bool) -> Result<()> {
        let Some(spec) = self.glass_spec else {
            self.glass = None;
            return Ok(());
        };
        if let Some(glass) = &mut self.glass
            && glass.supports(spec.style, gpu)
            && glass.update(spec)
            && glass.set_refraction(self.refraction.0, self.refraction.1)
        {
            return Ok(());
        }
        self.glass = None;
        let glass = GlassBackdrop::for_frame_with_refraction(
            self.dock_hwnd,
            spec,
            gpu,
            self.refraction.0,
            self.refraction.1,
        )
        .ok_or_else(|| PlatformError::Window("preview glass composition failed".into()))?;
        if let Some(popup) = glass.popup_hwnd() {
            configure_preview_window(popup);
        }
        glass.set_visible(true);
        self.glass = Some(glass);
        Ok(())
    }

    /// Re-asserts Z-order after presenting the Dock surface, waits for DWM
    /// composition to settle, and captures the live screen region.
    pub fn flush_and_capture(&mut self, gpu: bool) -> Result<DecodedImage> {
        let (cap_x, cap_y) = self.stage_origin;
        let (width, height) = self.stage_size;
        if width == 0 || height == 0 {
            return Err(PlatformError::Window(
                "flush_and_capture called before prepare_stage".to_string(),
            ));
        }

        self.update_glass(gpu)?;
        unsafe {
            SetWindowPos(
                self.backdrop_hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .map_err(|error| PlatformError::Window(error.to_string()))?;
            if let Some(popup) = self.glass.as_ref().and_then(GlassBackdrop::popup_hwnd) {
                SetWindowPos(
                    popup,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
                .map_err(|error| PlatformError::Window(error.to_string()))?;
            }
            SetWindowPos(
                self.dock_hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .map_err(|error| PlatformError::Window(error.to_string()))?;
            if windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.menu_hwnd).as_bool() {
                SetWindowPos(
                    self.menu_hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
                .map_err(|error| PlatformError::Window(error.to_string()))?;
            }
        }

        let settle_passes = if self.settled_once { 3 } else { 5 };
        for _ in 0..settle_passes {
            pump_ui_messages();
            unsafe {
                let _ = DwmFlush();
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        pump_ui_messages();
        self.settled_once = true;

        self.check_capture_area()?;
        let image = capture_screen_region(cap_x, cap_y, width, height)?;
        self.check_capture_area()?;
        Ok(image)
    }

    // A topmost external window can appear during the compositor wait. Reject
    // the capture rather than including any unrelated content in the output.
    fn check_capture_area(&self) -> Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::{
            GW_HWNDPREV, GetWindow, GetWindowRect, IsIconic, IsWindowVisible,
        };
        let (x, y) = self.stage_origin;
        let (width, height) = self.stage_size;
        let mut current = self.backdrop_hwnd;
        for _ in 0..512 {
            let Ok(hwnd) = (unsafe { GetWindow(current, GW_HWNDPREV) }) else {
                return Ok(());
            };
            current = hwnd;
            if hwnd == self.dock_hwnd
                || hwnd == self.menu_hwnd
                || self.glass.as_ref().and_then(GlassBackdrop::popup_hwnd) == Some(hwnd)
            {
                continue;
            }
            let mut rect = windows::Win32::Foundation::RECT::default();
            if unsafe {
                IsWindowVisible(hwnd).as_bool()
                    && !IsIconic(hwnd).as_bool()
                    && GetWindowRect(hwnd, &mut rect).is_ok()
            } && rect.left < x + width as i32
                && rect.right > x
                && rect.top < y + height as i32
                && rect.bottom > y
            {
                return Err(PlatformError::Window("preview area obscured".into()));
            }
        }
        Err(PlatformError::Window(
            "unstable preview window order".into(),
        ))
    }
}

impl Drop for LivePreviewStage {
    fn drop(&mut self) {
        self.glass.take();
        unsafe {
            let _ = ShowWindow(self.menu_hwnd, SW_HIDE);
            let _ = ShowWindow(self.dock_hwnd, SW_HIDE);
            let _ = ShowWindow(self.backdrop_hwnd, SW_HIDE);
            let _ = DestroyWindow(self.menu_hwnd);
            let _ = DestroyWindow(self.dock_hwnd);
            SetWindowLongPtrW(self.backdrop_hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.backdrop_hwnd);
            if !self.backdrop_state.is_null() {
                drop(Box::from_raw(self.backdrop_state));
                self.backdrop_state = ptr::null_mut();
            }
        }
        pump_ui_messages();
    }
}

fn ensure_preview_classes() -> Result<windows::Win32::Foundation::HINSTANCE> {
    let init = CLASSES_REGISTERED.get_or_init(|| {
        let instance = register_class(BACKDROP_WINDOW_CLASS, Some(backdrop_wndproc))
            .map_err(|error| error.to_string())?;
        register_class(DOCK_PREVIEW_CLASS, Some(noop_wndproc))
            .map_err(|error| error.to_string())?;
        register_class(MENU_PREVIEW_CLASS, Some(noop_wndproc))
            .map_err(|error| error.to_string())?;
        Ok(instance.0 as isize)
    });
    match init {
        Ok(raw) => Ok(windows::Win32::Foundation::HINSTANCE(*raw as *mut c_void)),
        Err(message) => Err(PlatformError::Window(message.clone())),
    }
}

fn configure_preview_window(hwnd: HWND) {
    let corner = DWMWCP_DONOTROUND;
    let disable_transitions = BOOL::from(true);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE).cast(),
            std::mem::size_of::<windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE>()
                as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disable_transitions as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}

fn pump_ui_messages() {
    let mut msg = MSG::default();
    let mut count = 0;
    while count < 128 && unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        count += 1;
    }
}

unsafe extern "system" fn noop_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn backdrop_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const BackdropPaintState;
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !ptr.is_null() && !hdc.is_invalid() {
                let state = unsafe { &*ptr };
                if state.bitmap.is_some() && state.width > 0 && state.height > 0 {
                    unsafe {
                        let _ = BitBlt(
                            hdc,
                            0,
                            0,
                            state.width as i32,
                            state.height as i32,
                            Some(state.dc),
                            0,
                            0,
                            SRCCOPY,
                        );
                    }
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct BackdropPaintState {
    dc: HDC,
    bitmap: Option<HBITMAP>,
    previous: HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
}

impl BackdropPaintState {
    fn new() -> Result<Self> {
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(PlatformError::Win32(
                "CreateCompatibleDC failed for preview backdrop".to_string(),
            ));
        }
        Ok(Self {
            dc,
            bitmap: None,
            previous: HGDIOBJ::default(),
            bits: ptr::null_mut(),
            width: 0,
            height: 0,
        })
    }

    fn set_rgba(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<()> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| PlatformError::Win32("backdrop size overflow".to_string()))?;
        if rgba.len() < expected {
            return Err(PlatformError::Win32(
                "backdrop RGBA buffer is smaller than width * height * 4".to_string(),
            ));
        }
        if self.bitmap.is_none() || self.width != width || self.height != height {
            self.release_bitmap();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: expected as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = unsafe {
                CreateDIBSection(Some(self.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            }
            .map_err(|error| PlatformError::win32(&error))?;
            if bits.is_null() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(bitmap.0));
                }
                return Err(PlatformError::Win32(
                    "CreateDIBSection returned null pixels".to_string(),
                ));
            }
            let previous = unsafe { SelectObject(self.dc, HGDIOBJ(bitmap.0)) };
            self.bitmap = Some(bitmap);
            self.previous = previous;
            self.bits = bits.cast::<u8>();
            self.width = width;
            self.height = height;
        }
        let dst = unsafe { std::slice::from_raw_parts_mut(self.bits, expected) };
        let (dst_chunks, _) = dst.as_chunks_mut::<4>();
        let (src_chunks, _) = rgba[..expected].as_chunks::<4>();
        for (dst_px, src_px) in dst_chunks.iter_mut().zip(src_chunks.iter()) {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = 255;
        }
        Ok(())
    }

    fn release_bitmap(&mut self) {
        if let Some(bitmap) = self.bitmap.take() {
            unsafe {
                if !self.previous.is_invalid() {
                    let _ = SelectObject(self.dc, self.previous);
                    self.previous = HGDIOBJ::default();
                }
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
        }
        self.bits = ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }
}

impl Drop for BackdropPaintState {
    fn drop(&mut self) {
        self.release_bitmap();
        if !self.dc.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

fn capture_screen_region(x: i32, y: i32, width: u32, height: u32) -> Result<DecodedImage> {
    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return Err(PlatformError::Win32(
            "GetDC(None) failed during screen capture".to_string(),
        ));
    }
    let result = capture_from_dc(screen_dc, x, y, width, height);
    unsafe {
        let _ = ReleaseDC(None, screen_dc);
    }
    result
}

fn capture_from_dc(
    source_dc: HDC,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<DecodedImage> {
    let mem_dc = unsafe { CreateCompatibleDC(Some(source_dc)) };
    if mem_dc.is_invalid() {
        return Err(PlatformError::Win32(
            "CreateCompatibleDC failed during screen capture".to_string(),
        ));
    }
    let byte_len = (width as usize) * (height as usize) * 4;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: byte_len as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = ptr::null_mut();
    let bitmap =
        unsafe { CreateDIBSection(Some(mem_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) };
    let Ok(bitmap) = bitmap else {
        unsafe {
            let _ = DeleteDC(mem_dc);
        }
        return Err(PlatformError::Win32(
            "CreateDIBSection failed during screen capture".to_string(),
        ));
    };
    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(mem_dc);
        }
        return Err(PlatformError::Win32(
            "capture DIBSection returned null bits".to_string(),
        ));
    }

    let previous = unsafe { SelectObject(mem_dc, HGDIOBJ(bitmap.0)) };
    let blt = unsafe {
        BitBlt(
            mem_dc,
            0,
            0,
            width as i32,
            height as i32,
            Some(source_dc),
            x,
            y,
            SRCCOPY,
        )
    };
    let mut rgba = Vec::new();
    if blt.is_ok() {
        let src = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), byte_len) };
        rgba = vec![0u8; byte_len];
        let (dst_chunks, _) = rgba.as_chunks_mut::<4>();
        let (src_chunks, _) = src.as_chunks::<4>();
        for (dst_px, src_px) in dst_chunks.iter_mut().zip(src_chunks.iter()) {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = 255;
        }
    }

    unsafe {
        if !previous.is_invalid() {
            let _ = SelectObject(mem_dc, previous);
        }
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(mem_dc);
    }

    blt.map_err(|error| PlatformError::win32(&error))?;
    Ok(DecodedImage {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_scan_returns_valid_lnk_entries() {
        let shortcuts = enumerate_shortcut_candidates();
        for entry in shortcuts.iter().take(10) {
            assert!(!entry.display_name.is_empty());
            assert!(entry.shortcut_path.is_file());
        }
    }
}
