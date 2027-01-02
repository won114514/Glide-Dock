//! One continuous Windows.UI.Composition backdrop. Hardware foregrounds
//! share the Dock HWND with the lower visual. Software foregrounds need a
//! non-interactive host beneath the DIB. Blur always covers the full capsule.
//! Opacity only affects the tint, never the coverage of the filtered image.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;

use dock_core::models::BackgroundStyle;
use dock_core::theme::ResolvedTheme;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBackdropBrush, CompositionColorBrush, CompositionRoundedRectangleGeometry,
    Compositor, ContainerVisual, SpriteVisual,
};
use windows::Win32::Foundation::{
    E_INVALIDARG, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RPC_E_CHANGED_MODE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DWMWINDOWATTRIBUTE, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, EndPaint, HGDIOBJ,
    PAINTSTRUCT, RGN_AND, SetWindowRgn,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
    HTTRANSPARENT, IsWindowVisible, MA_NOACTIVATE, PostMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WINDOW_EX_STYLE, WINDOWPOS, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT,
    WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, IUnknown, Interface, PCWSTR, Result};
use windows_numerics::{Vector2, Vector3};

use crate::window::{register_class, wide};

mod effects;
mod material;

use material::{Material, Refraction};

/// Window class used by the composition backdrop.
pub const GLASS_WINDOW_CLASS: &str = "Glide-Dock.GlassBackdrop";

/// Posted to the dock HWND when the backdrop's Z-order or visibility drifts
/// out of alignment with the dock window.
pub const WM_APP_GLASS_Z_DRIFT: u32 = 0x8000 + 15;

const DWMWA_USE_HOSTBACKDROPBRUSH: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(17);
const DWMWA_BORDER_COLOR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(34);
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
const WS_EX_NOREDIRECTION: WINDOW_EX_STYLE = WINDOW_EX_STYLE(0x0020_0000);

/// Geometry, material style, theme, opacity, and DPI parameters for [`GlassBackdrop`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassSpec {
    /// Window X coordinate in physical screen pixels.
    pub x: i32,
    /// Window Y coordinate in physical screen pixels.
    pub y: i32,
    /// Capsule width in physical pixels.
    pub width: u32,
    /// Capsule height in physical pixels.
    pub height: u32,
    /// Corner radius in physical pixels.
    pub radius: f32,
    /// Native backdrop material style (`Frosted`, `LiquidGlass`, or `Crystal`).
    pub style: BackgroundStyle,
    /// Whether the active resolved theme is dark.
    pub dark: bool,
    /// Configured dock background opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Monitor DPI scale factor (`1.0` = 96 DPI).
    pub dpi_scale: f32,
    /// Optional visible height cutoff (in pixels) while sliding into auto-hide.
    pub clip_bottom_px: Option<u32>,
}

#[repr(C)]
struct DispatcherQueueOptions {
    size: u32,
    thread_type: i32,
    apartment_type: i32,
}

#[link(name = "CoreMessaging")]
unsafe extern "system" {
    fn CreateDispatcherQueueController(
        options: DispatcherQueueOptions,
        controller: *mut *mut c_void,
    ) -> windows::core::HRESULT;
}

use std::sync::atomic::{AtomicBool, Ordering};

/// Suppresses self-triggered [`WM_APP_GLASS_Z_DRIFT`] posts while
/// `place_dock_stack` is executing an atomic batch.
static SUPPRESS_Z_DRIFT: AtomicBool = AtomicBool::new(false);
/// Coalesces concurrent [`WM_APP_GLASS_Z_DRIFT`] posts until handled.
static Z_DRIFT_POSTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_z_drift_suppressed(suppressed: bool) {
    SUPPRESS_Z_DRIFT.store(suppressed, Ordering::Release);
}

/// Clears the coalescing latch after the Dock processes [`WM_APP_GLASS_Z_DRIFT`].
pub fn clear_glass_z_drift_pending() {
    Z_DRIFT_POSTED.store(false, Ordering::Release);
}

fn post_z_drift_coalesced(dock: HWND) {
    if Z_DRIFT_POSTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let posted =
            unsafe { PostMessageW(Some(dock), WM_APP_GLASS_Z_DRIFT, WPARAM(0), LPARAM(0)) };
        if posted.is_err() {
            Z_DRIFT_POSTED.store(false, Ordering::Release);
        }
    }
}

unsafe extern "system" fn glass_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let _ = unsafe { BeginPaint(hwnd, &mut paint) };
            let _ = unsafe { EndPaint(hwnd, &paint) };
            LRESULT(0)
        }
        WM_WINDOWPOSCHANGING => {
            let wp = lparam.0 as *mut WINDOWPOS;
            if !wp.is_null() {
                let raw_dock = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
                if raw_dock != 0 {
                    let dock = HWND(raw_dock as *mut c_void);
                    if crate::window::is_window(dock) && !unsafe { IsWindowVisible(dock) }.as_bool()
                    {
                        // Never allow the backdrop window to enter visibility independently
                        // while the Dock window itself is hidden.
                        unsafe {
                            (*wp).flags.0 &= !SWP_SHOWWINDOW.0;
                        }
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_WINDOWPOSCHANGED => {
            let wp = lparam.0 as *const WINDOWPOS;
            if !wp.is_null() {
                let flags = unsafe { (*wp).flags };
                let raw_dock = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
                if raw_dock != 0 {
                    let dock = HWND(raw_dock as *mut c_void);
                    if crate::window::is_window(dock) {
                        let dock_visible = unsafe { IsWindowVisible(dock) }.as_bool();
                        let glass_visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
                        if glass_visible && !dock_visible {
                            unsafe {
                                let _ = ShowWindow(hwnd, SW_HIDE);
                            }
                            post_z_drift_coalesced(dock);
                        } else if !SUPPRESS_Z_DRIFT.load(Ordering::Acquire)
                            && ((flags.0 & SWP_NOZORDER.0) == 0
                                || (flags.0 & SWP_SHOWWINDOW.0) != 0)
                            && dock_visible
                            && glass_visible
                            && (!crate::window::is_glass_immediately_below(dock, hwnd)
                                || crate::window::is_glass_above_dock(dock, hwnd))
                        {
                            post_z_drift_coalesced(dock);
                        }
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

thread_local! {
    /// Whether this thread already holds the WinRT apartment reference.
    static WINRT_APARTMENT: Cell<bool> = const { Cell::new(false) };
    /// Thread-owned dispatcher queue controller for `Windows.UI.Composition`.
    static DISPATCHER_QUEUE: RefCell<Option<IUnknown>> = const { RefCell::new(None) };
}

fn ensure_dispatcher_queue() -> bool {
    if DISPATCHER_QUEUE.with(|slot| slot.borrow().is_some()) {
        return true;
    }
    let options = DispatcherQueueOptions {
        size: std::mem::size_of::<DispatcherQueueOptions>() as u32,
        thread_type: 2,    // DQTYPE_THREAD_CURRENT
        apartment_type: 2, // DQTAT_COM_STA
    };
    let mut controller = ptr::null_mut();
    let hr = unsafe { CreateDispatcherQueueController(options, &mut controller) };
    if hr.is_ok() && !controller.is_null() {
        let dispatcher = unsafe { IUnknown::from_raw(controller) };
        DISPATCHER_QUEUE.with(|slot| *slot.borrow_mut() = Some(dispatcher));
        return true;
    }
    if hr == windows::core::HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) {
        return true;
    }
    tracing::warn!(?hr, "dispatcher queue unavailable for composition backdrop");
    false
}

/// Gives the calling thread a WinRT apartment for `Windows.UI.Composition`.
///
/// The reference is never released because the backdrop outlives nothing else on the
/// dock's UI thread, so `RoInitialize` must run once: every call adds to the per-thread
/// count that no `RoUninitialize` will ever bring back down.
///
/// Returns `false` when no apartment could be established, so the caller degrades to the
/// painted backdrop instead of building a visual tree that cannot be resolved.
fn ensure_winrt_apartment() -> bool {
    if WINRT_APARTMENT.with(|held| held.get()) {
        return true;
    }
    static MTA_PIN: std::sync::Once = std::sync::Once::new();
    MTA_PIN.call_once(|| {
        // Keep the process COM/WinRT runtime alive across STA thread exits so
        // `windows_core`'s process-global `FactoryCache` pointers never dangle.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    // An apartment another component opened (typically MTA) still resolves activation,
    // and the mode cannot be changed from here anyway.
    let initialized = match unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
        Ok(()) => true,
        Err(error) if error.code() == RPC_E_CHANGED_MODE => true,
        Err(error) => {
            tracing::warn!(%error, "WinRT apartment unavailable; using painted backdrop");
            false
        }
    };
    WINRT_APARTMENT.with(|held| held.set(initialized));
    initialized
}

/// Only the separate compatibility host owns and manipulates a native window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    Dock,
    Popup,
    /// Keep a working popup if this desktop rejected a lower target.
    /// A fresh attempt is only warranted during an explicit rebuild.
    PopupFallback,
}

impl Host {
    fn wants_dock(style: BackgroundStyle, gpu: bool) -> bool {
        // Only an upper composition foreground can sit above this visual.
        gpu && style.uses_native_backdrop()
    }

    fn supports(self, style: BackgroundStyle, gpu: bool) -> bool {
        match self {
            Self::Dock => Self::wants_dock(style, gpu),
            Self::Popup => !Self::wants_dock(style, gpu),
            Self::PopupFallback => true,
        }
    }
}

/// A live host-backdrop glass rectangle.
pub struct GlassBackdrop {
    hwnd: HWND,
    host: Host,
    underlay_visible: Cell<bool>,
    offset: (i32, i32),
    _target: Option<DesktopWindowTarget>,
    _root: ContainerVisual,
    _content: ContainerVisual,
    outer_clip_geom: windows::UI::Composition::CompositionRectangleGeometry,
    geometry: CompositionRoundedRectangleGeometry,
    tint: CompositionColorBrush,
    host_brush: CompositionBackdropBrush,
    material: Material,
    last_corner: f32,
    input_bounds: (u32, u32, u32, Option<u32>),
    backdrop: SpriteVisual,
    _tint_visual: SpriteVisual,
    compositor: Compositor,
    last_spec: Option<GlassSpec>,
}

impl GlassBackdrop {
    /// Attaches an independent background visual to the lower composition
    /// target. The caller retains sole ownership of the HWND and input mask.
    /// The foreground must be presented via the upper composition target.
    fn attach_to_dock(dock: HWND, spec: GlassSpec, mode: Refraction) -> Option<Self> {
        if !crate::window::is_window(dock)
            || !ensure_winrt_apartment()
            || !ensure_dispatcher_queue()
        {
            return None;
        }
        Self::build(dock, spec, Host::Dock, mode)
    }

    /// Only return a handle when window placement, visibility and Z-order
    /// actually have to be synchronized with a second HWND.
    #[must_use]
    pub fn popup_hwnd(&self) -> Option<HWND> {
        (self.host != Host::Dock).then_some(self.hwnd)
    }

    /// Whether this host can be reused for an upcoming foreground and style.
    #[must_use]
    pub fn supports(&self, style: BackgroundStyle, gpu: bool) -> bool {
        self.host.supports(style, gpu)
    }

    /// Build the requested material once, before first presentation. The target
    /// starts hidden so it cannot cover a CPU frame during a backend change.
    pub fn for_frame_with_refraction(
        dock: HWND,
        spec: GlassSpec,
        gpu: bool,
        enabled: bool,
        precise: bool,
    ) -> Option<Self> {
        let mode = Refraction::select(enabled, precise);
        let attach = Host::wants_dock(spec.style, gpu);
        if attach {
            if let Some(glass) = Self::attach_to_dock(dock, spec, mode).filter(Self::is_valid) {
                return Some(glass);
            }
            tracing::warn!("Cannot attach the backdrop to the Dock; using a compatibility window");
        }
        let mut glass = Self::create_hidden(spec, mode)?;
        if attach {
            glass.host = Host::PopupFallback;
        }
        Some(glass)
    }

    /// Creates the glass window and builds its composition tree while keeping
    /// the HWND hidden so callers can commit Dock content and atomically show both.
    fn create_hidden(spec: GlassSpec, mode: Refraction) -> Option<Self> {
        if !ensure_winrt_apartment() || !ensure_dispatcher_queue() {
            return None;
        }
        let instance = register_class(GLASS_WINDOW_CLASS, Some(glass_wndproc)).ok()?;
        let class = wide(GLASS_WINDOW_CLASS);
        let title = wide("Glide-Dock Glass");
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTION | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                PCWSTR::from_raw(class.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                WS_POPUP,
                spec.x,
                spec.y,
                spec.width.max(1) as i32,
                spec.height.max(1) as i32,
                None,
                None,
                Some(instance),
                None,
            )
        } {
            Ok(hwnd) => hwnd,
            Err(error) => {
                tracing::warn!(%error, "CreateWindowExW failed for glass backdrop");
                return None;
            }
        };

        let glass = Self::build(hwnd, spec, Host::Popup, mode);
        if glass.is_none() && crate::window::is_window(hwnd) {
            tracing::info!("Windows.UI.Composition Gaussian frosted backdrop unavailable");
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        glass
    }

    /// Registers `dock` so `WM_WINDOWPOSCHANGED` on this backdrop posts
    /// [`WM_APP_GLASS_Z_DRIFT`] whenever `glass` drifts out of alignment.
    pub fn set_z_observer(&self, dock: HWND) {
        if self.popup_hwnd().is_some() && crate::window::is_window(self.hwnd) {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, dock.0 as isize);
            }
        }
    }

    fn build(hwnd: HWND, spec: GlassSpec, host: Host, mode: Refraction) -> Option<Self> {
        let enable: i32 = 1;
        let attribute = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                (&enable as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            )
        };
        if let Err(error) = attribute {
            tracing::warn!(?error, "DWMWA_USE_HOSTBACKDROPBRUSH failed");
            return None;
        }
        let no_border = DWMWA_COLOR_NONE;
        let corner = DWMWCP_DONOTROUND;
        let disable_transitions = BOOL::from(true);
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&no_border as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::from_ref(&corner).cast(),
                std::mem::size_of_val(&corner) as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                std::ptr::from_ref(&disable_transitions).cast(),
                std::mem::size_of_val(&disable_transitions) as u32,
            );
        }

        let compositor = match Compositor::new() {
            Ok(compositor) => compositor,
            Err(error) => {
                tracing::warn!(%error, "Compositor::new failed for glass backdrop");
                return None;
            }
        };
        let interop: ICompositorDesktopInterop = match compositor.cast() {
            Ok(interop) => interop,
            Err(error) => {
                tracing::warn!(%error, "ICompositorDesktopInterop cast failed for glass backdrop");
                return None;
            }
        };
        let target = match unsafe { interop.CreateDesktopWindowTarget(hwnd, false) } {
            Ok(target) => target,
            Err(error) => {
                tracing::warn!(%error, "CreateDesktopWindowTarget failed for glass backdrop");
                return None;
            }
        };

        let root = compositor.CreateContainerVisual().ok()?;
        if host == Host::Dock {
            root.SetIsVisible(false).ok()?;
        }
        // The main HWND also reserves space for enlarged icons and labels.
        // Only the capsule needs a blur surface. Size it in commit_visuals.
        let outer_clip_geom = compositor.CreateRectangleGeometry().ok()?;
        outer_clip_geom
            .SetSize(Vector2::new(
                spec.width.max(1) as f32,
                spec.height.max(1) as f32,
            ))
            .ok()?;
        let outer_clip = compositor
            .CreateGeometricClipWithGeometry(&outer_clip_geom)
            .ok()?;
        root.SetClip(&outer_clip).ok()?;

        let content = compositor.CreateContainerVisual().ok()?;
        content
            .SetRelativeSizeAdjustment(Vector2::new(1.0, 1.0))
            .ok()?;
        root.Children().ok()?.InsertAtTop(&content).ok()?;

        let geometry = compositor.CreateRoundedRectangleGeometry().ok()?;
        geometry
            .SetSize(Vector2::new(
                spec.width.max(1) as f32,
                spec.height.max(1) as f32,
            ))
            .ok()?;
        let corner_radius = spec.radius.max(0.0);
        geometry
            .SetCornerRadius(Vector2::new(corner_radius, corner_radius))
            .ok()?;
        let clip = compositor.CreateGeometricClipWithGeometry(&geometry).ok()?;
        content.SetClip(&clip).ok()?;

        let host_brush = match compositor.CreateHostBackdropBrush() {
            Ok(brush) => brush,
            Err(error) => {
                tracing::warn!(%error, "CreateHostBackdropBrush failed for glass backdrop");
                return None;
            }
        };
        let material = Material::new(&compositor, &host_brush, spec, mode)
            .inspect_err(|error| tracing::warn!(%error, "could not create glass material"))
            .ok()?;
        let backdrop = compositor.CreateSpriteVisual().ok()?;
        backdrop
            .SetRelativeSizeAdjustment(Vector2::new(1.0, 1.0))
            .ok()?;
        material
            .attach(&backdrop)
            .inspect_err(|error| tracing::warn!(%error, "could not attach glass material"))
            .ok()?;
        content.Children().ok()?.InsertAtTop(&backdrop).ok()?;

        let tint_visual = compositor.CreateSpriteVisual().ok()?;
        tint_visual
            .SetRelativeSizeAdjustment(Vector2::new(1.0, 1.0))
            .ok()?;
        let tint = compositor
            .CreateColorBrushWithColor(tint_color(spec.style, spec.dark, spec.opacity))
            .ok()?;
        tint_visual.SetBrush(&tint).ok()?;
        content.Children().ok()?.InsertAtTop(&tint_visual).ok()?;
        target.SetRoot(&root).ok()?;

        let mut glass = Self {
            hwnd,
            host,
            underlay_visible: Cell::new(false),
            offset: (0, 0),
            _target: Some(target),
            _root: root,
            _content: content,
            outer_clip_geom,
            geometry,
            tint,
            host_brush,
            material,
            last_corner: -1.0,
            input_bounds: (0, 0, 0, None),
            backdrop,
            _tint_visual: tint_visual,
            compositor,
            last_spec: None,
        };
        if !glass.update_visuals_only(spec) {
            return None;
        }
        Some(glass)
    }

    /// The style used for the last successfully constructed backdrop brush.
    pub fn style(&self) -> BackgroundStyle {
        self.material.style()
    }

    /// Probes the HWND, DWM and attached composition tree on shell changes.
    /// Does not depend on visibility, so a parked backdrop can be checked too.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.last_spec.is_some()
            && crate::window::is_window(self.hwnd)
            && unsafe { windows::Win32::Graphics::Dwm::DwmIsCompositionEnabled() }
                .is_ok_and(|enabled| enabled.as_bool())
            && self._target.as_ref().is_some_and(|t| t.Root().is_ok())
            && self._root.Opacity().is_ok()
            && self.outer_clip_geom.Size().is_ok()
            && self.geometry.Size().is_ok()
            && self.backdrop.Brush().is_ok()
            && self.tint.Color().is_ok()
    }

    /// Performs a stricter composition check (including `DwmFlush`) on DWM or
    /// power-resume notifications so healthy backdrops are not torn down.
    #[must_use]
    pub fn is_composition_healthy(&self) -> bool {
        self.is_valid() && unsafe { DwmFlush() }.is_ok()
    }

    /// Shows or hides the backdrop without tearing down the composition tree.
    pub fn set_visible(&self, visible: bool) {
        if self.host == Host::Dock {
            if self.underlay_visible.get() != visible && self._root.SetIsVisible(visible).is_ok() {
                self.underlay_visible.set(visible);
            }
            return;
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    /// Updates bounds, radius, tint, and DPI-scaled blur sigma when `spec`
    /// changed since the previous commit.
    pub fn update(&mut self, spec: GlassSpec) -> bool {
        if self.host == Host::Dock {
            return self.update_visuals_only(spec);
        }
        if self.last_spec == Some(spec) {
            return true;
        }
        if self.last_spec.is_none_or(|prev| {
            (prev.x, prev.y, prev.width, prev.height) != (spec.x, spec.y, spec.width, spec.height)
        }) && unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                spec.x,
                spec.y,
                spec.width.max(1) as i32,
                spec.height.max(1) as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .is_err()
        {
            self.last_spec = None;
            return false;
        }
        self.update_visuals_only(spec)
    }

    /// Applies visual changes after a paired window move. A partial update
    /// invalidates all cached properties so the next attempt repairs them.
    pub fn update_visuals_only(&mut self, spec: GlassSpec) -> bool {
        if self.host == Host::Dock {
            if !Host::wants_dock(spec.style, true) {
                return false;
            }
            let mut point = windows::Win32::Foundation::POINT {
                x: spec.x,
                y: spec.y,
            };
            if !unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut point) }
                .as_bool()
            {
                return false;
            }
            if self.offset != (point.x, point.y) {
                if self
                    ._root
                    .SetOffset(Vector3::new(point.x as f32, point.y as f32, 0.0))
                    .is_err()
                {
                    return false;
                }
                self.offset = (point.x, point.y);
            }
        }
        if self.last_spec == Some(spec) {
            return true;
        }
        let prev = self.last_spec.take();
        if let Err(error) = self.commit_visuals(prev, spec) {
            tracing::warn!(%error, "could not update glass composition");
            return false;
        }
        self.last_spec = Some(spec);
        true
    }

    fn commit_visuals(&mut self, prev: Option<GlassSpec>, spec: GlassSpec) -> Result<()> {
        let width = spec.width.max(1);
        let height = spec.height.max(1);
        let visible_h = spec.clip_bottom_px.filter(|&h| h < height);
        let resized = prev.is_none_or(|p| (p.width, p.height) != (spec.width, spec.height));
        let clipped = prev.is_none_or(|p| p.clip_bottom_px != spec.clip_bottom_px);
        let rounded = prev.is_none_or(|p| p.radius != spec.radius);
        if resized || clipped {
            self.outer_clip_geom.SetSize(Vector2::new(
                width as f32,
                visible_h.unwrap_or(height) as f32,
            ))?;
        }
        if resized {
            let size = Vector2::new(width as f32, height as f32);
            self._root.SetSize(size)?;
            self.geometry.SetSize(size)?;
        }
        let corner = (spec.radius * 2.0).clamp(0.0, width.min(height) as f32);
        if self.popup_hwnd().is_some()
            && (resized || clipped || rounded)
            && !self.clip_input_bounds(width, height, corner.ceil() as u32, visible_h)
        {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        if (corner - self.last_corner).abs() > 1e-3 {
            self.geometry
                .SetCornerRadius(Vector2::new(corner / 2.0, corner / 2.0))?;
            self.last_corner = corner;
        }
        if prev
            .is_none_or(|p| (p.style, p.dark, p.opacity) != (spec.style, spec.dark, spec.opacity))
        {
            self.tint
                .SetColor(tint_color(spec.style, spec.dark, spec.opacity))?;
        }
        self.material.update(
            &self.compositor,
            &self.host_brush,
            &self.backdrop,
            spec,
            self.material.requested(),
            resized || rounded,
        )
    }

    // Win32 can hit-test the glass HWND outside its rounded visual capsule.
    // `CreateRoundRectRgn` excludes right/bottom edges (+1 fixes the 1px clip),
    // and shrinking the 1-bit GDI ellipse diameter by 6 px keeps it ~1.24 px
    // outside the anti-aliased composition curve so corners stay smooth without
    // jagged staircase artifacts.
    fn clip_input_bounds(
        &mut self,
        width: u32,
        height: u32,
        diameter: u32,
        visible_height: Option<u32>,
    ) -> bool {
        let region_diameter = diameter.saturating_sub(6);
        let key = (width, height, region_diameter, visible_height);
        if self.input_bounds == key {
            return true;
        }
        unsafe {
            let region = if region_diameter == 0 {
                CreateRectRgn(0, 0, width as i32, height as i32)
            } else {
                CreateRoundRectRgn(
                    0,
                    0,
                    width as i32 + 1,
                    height as i32 + 1,
                    region_diameter as i32,
                    region_diameter as i32,
                )
            };
            if !region.is_invalid() {
                if let Some(vis_h) = visible_height {
                    let clip = CreateRectRgn(0, 0, width as i32 + 1, vis_h as i32);
                    if clip.is_invalid() {
                        let _ = DeleteObject(HGDIOBJ(region.0));
                        return false;
                    }
                    let combined = CombineRgn(Some(region), Some(region), Some(clip), RGN_AND);
                    let _ = DeleteObject(HGDIOBJ(clip.0));
                    if combined.0 == 0 {
                        let _ = DeleteObject(HGDIOBJ(region.0));
                        return false;
                    }
                }
                if SetWindowRgn(self.hwnd, Some(region), false) == 0 {
                    let _ = DeleteObject(HGDIOBJ(region.0));
                } else {
                    self.input_bounds = key;
                    return true;
                }
            }
        }
        false
    }

    /// Forces DWM to process pending composition changes before returning.
    pub fn flush(&self) {
        unsafe {
            let _ = DwmFlush();
        }
    }

    /// Places the backdrop immediately below the layered dock window.
    pub fn place_below(&self, dock: HWND) {
        if self.host == Host::Dock {
            return;
        }
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(dock),
                0,
                0,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                    | SWP_NOACTIVATE,
            );
        }
    }

    /// Switch optical quality in place. Neither the foreground nor the host
    /// backdrop brush is replaced during a preference change.
    pub fn set_refraction(&mut self, enabled: bool, precise: bool) -> bool {
        let Some(spec) = self.last_spec else {
            return false;
        };
        let mode = Refraction::select(enabled, precise);
        if mode == self.material.requested() {
            return true;
        }
        self.material
            .update(
                &self.compositor,
                &self.host_brush,
                &self.backdrop,
                spec,
                mode,
                false,
            )
            .inspect_err(|error| tracing::warn!(%error, "could not select glass material"))
            .is_ok()
    }
}

impl Drop for GlassBackdrop {
    fn drop(&mut self) {
        // Detach and close the composition target and compositor before the
        // HWND disappears so DComp tears down cleanly before reuse.
        if let Some(target) = self._target.take() {
            let _ = target.SetRoot(None::<&windows::UI::Composition::Visual>);
            let _ = target.Close();
        }
        let _ = self.compositor.Close();
        if self.popup_hwnd().is_some() && !self.hwnd.is_invalid() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn tint_color(style: BackgroundStyle, dark: bool, opacity: f32) -> Color {
    let theme = if dark {
        ResolvedTheme::Dark
    } else {
        ResolvedTheme::Light
    };
    let effective = if style.uses_native_backdrop() {
        style
    } else {
        BackgroundStyle::Frosted
    };
    let c = theme.background_tint(effective, opacity);
    Color {
        A: c.a,
        R: c.r,
        G: c.g,
        B: c.b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use material::blur_sigma_for_style;

    #[test]
    fn only_upper_gpu_foregrounds_can_share_a_window_with_host_glass() {
        for style in [
            BackgroundStyle::Frosted,
            BackgroundStyle::Crystal,
            BackgroundStyle::LiquidGlass,
        ] {
            assert!(Host::Dock.supports(style, true));
            assert!(!Host::Dock.supports(style, false));
            assert!(Host::Popup.supports(style, false));
            assert!(!Host::Popup.supports(style, true));
            assert!(Host::PopupFallback.supports(style, true));
        }
    }

    #[test]
    fn winrt_apartment_is_per_thread_and_idempotent() {
        assert!(ensure_winrt_apartment());
        assert!(
            ensure_winrt_apartment(),
            "a repeated backdrop setup must not add another apartment reference"
        );
        let other = std::thread::spawn(ensure_winrt_apartment)
            .join()
            .expect("thread");
        assert!(other, "a fresh thread gets its own reference");
    }

    #[test]
    fn repeated_backdrops_cycle_every_material_on_one_apartment() {
        let _desktop = crate::window::desktop_test_guard();
        let base = GlassSpec {
            x: 0,
            y: 0,
            width: 240,
            height: 64,
            radius: 24.0,
            style: BackgroundStyle::Frosted,
            dark: true,
            opacity: 0.78,
            dpi_scale: 1.0,
            clip_bottom_px: None,
        };
        let mut created = 0;
        for round in 0..3u32 {
            let dark = round % 2 == 0;
            let Some(mut backdrop) =
                GlassBackdrop::create_hidden(GlassSpec { dark, ..base }, Refraction::Standard)
            else {
                continue;
            };
            created += 1;
            for style in BackgroundStyle::ALL {
                backdrop.update(GlassSpec {
                    style,
                    dark,
                    ..base
                });
                backdrop.flush();
            }
            assert!(
                ensure_winrt_apartment(),
                "cycling materials must not lose the apartment"
            );
        }
        if created == 0 {
            eprintln!("skipped: composition backdrop unavailable on this host");
        }
        assert!(
            WINRT_APARTMENT.with(|held| held.get()),
            "repeated backdrop creation must still hold exactly one apartment reference"
        );
    }

    #[test]
    #[ignore = "Windows 11 host composition"]
    fn probe_continuous_liquid_filter() {
        let _desktop = crate::window::desktop_test_guard();
        let mut spec = GlassSpec {
            x: -30000,
            y: -30000,
            width: 420,
            height: 84,
            radius: 26.,
            style: BackgroundStyle::LiquidGlass,
            dark: true,
            opacity: 0.2,
            dpi_scale: 1.25,
            clip_bottom_px: None,
        };
        let mut glass = GlassBackdrop::create_hidden(spec, Refraction::Standard).unwrap();
        let original = glass.backdrop.Brush().unwrap();
        let source = glass.host_brush.clone();
        for enabled in [true, false, true] {
            assert!(glass.set_refraction(enabled, false));
            assert!(glass.set_refraction(enabled, false));
            let mode = Refraction::select(enabled, false);
            for (width, opacity) in [(490, 0.0), (520, 0.2), (660, 0.3), (440, 0.78), (420, 1.0)] {
                spec.width = width;
                spec.opacity = opacity;
                assert!(glass.update(spec));
                assert_eq!(
                    glass.backdrop.Brush().unwrap(),
                    original,
                    "bounds change rebuilt the effect"
                );
                assert_eq!(glass._root.Opacity().unwrap(), 1.0);
                let scale = glass.backdrop.Scale().unwrap();
                let offset = glass.backdrop.RelativeOffsetAdjustment().unwrap();
                assert_eq!(scale, Vector3::new(1., 1., 1.));
                glass.material.verify_lens(mode, width);
                assert!((offset.X + scale.X * 0.5 - 0.5).abs() < 0.0001);
                assert!((offset.Y + scale.Y * 0.5 - 0.5).abs() < 0.0001);
            }
        }
        assert!(glass.set_refraction(true, true));
        glass.material.verify_lens(Refraction::Precise, spec.width);
        let precise = glass.backdrop.Brush().unwrap();
        for width in [600, 1000, 440, 420] {
            spec.width = width;
            assert!(glass.update(spec));
            assert!(glass.set_refraction(true, true));
            assert_eq!(glass.backdrop.Brush().unwrap(), precise);
            glass.material.verify_lens(Refraction::Precise, width);
        }
        assert!(glass.set_refraction(true, false));
        glass.material.verify_lens(Refraction::Standard, spec.width);
        spec.style = BackgroundStyle::Crystal;
        assert!(glass.update(spec));
        assert_eq!(glass.backdrop.Opacity().unwrap(), 1.0);
        assert_eq!(glass.backdrop.Scale().unwrap(), Vector3::new(1., 1., 1.));
        let crystal = glass.backdrop.Brush().unwrap();
        assert!(glass.set_refraction(false, true));
        assert_eq!(glass.backdrop.Brush().unwrap(), crystal);
        spec.style = BackgroundStyle::LiquidGlass;
        assert!(glass.update(spec));
        glass.material.verify_lens(Refraction::Soft, spec.width);
        assert!(glass.set_refraction(true, true));
        let same = glass.backdrop.Brush().unwrap();
        spec.dark = !spec.dark;
        spec.radius = 30.;
        spec.clip_bottom_px = Some(52);
        assert!(glass.update(spec));
        assert_eq!(glass.backdrop.Brush().unwrap(), same);
        // A fractional scale change still affects mask insets even when
        // the rounded blur radius would not change.
        spec.dpi_scale = 1.26;
        assert!(glass.update(spec));
        assert_ne!(glass.backdrop.Brush().unwrap(), same);
        glass.material.verify_lens(Refraction::Precise, spec.width);
        assert_eq!(glass.host_brush, source);
        assert_eq!(glass.backdrop.Scale().unwrap(), Vector3::new(1., 1., 1.));
    }

    #[test]
    fn blur_sigma_scales_with_dpi() {
        let s1 = blur_sigma_for_style(BackgroundStyle::Frosted, 1.0);
        let s15 = blur_sigma_for_style(BackgroundStyle::Frosted, 1.5);
        let s2 = blur_sigma_for_style(BackgroundStyle::Frosted, 2.0);
        assert!((s1 - (18.0_f32 * 19.0).sqrt()).abs() < 0.01);
        assert!((s15 - (27.0_f32 * 28.0).sqrt()).abs() < 0.01);
        assert!((s2 - (36.0_f32 * 37.0).sqrt()).abs() < 0.01);
        assert!(s1 < s15 && s15 < s2);

        let c1 = blur_sigma_for_style(BackgroundStyle::Crystal, 1.0);
        let c2 = blur_sigma_for_style(BackgroundStyle::Crystal, 2.0);
        assert!((c1 - (6.0_f32 * 7.0).sqrt()).abs() < 0.01);
        assert!((c2 - (12.0_f32 * 13.0).sqrt()).abs() < 0.01);
        assert!(c1 < s1 && c2 < s2);

        let l1 = blur_sigma_for_style(BackgroundStyle::LiquidGlass, 1.0);
        let l15 = blur_sigma_for_style(BackgroundStyle::LiquidGlass, 1.5);
        let l2 = blur_sigma_for_style(BackgroundStyle::LiquidGlass, 2.0);
        assert!((l1 - (5.0_f32 * 6.0).sqrt()).abs() < 0.01);
        assert!((l15 - (8.0_f32 * 9.0).sqrt()).abs() < 0.01);
        assert!((l2 - (10.0_f32 * 11.0).sqrt()).abs() < 0.01);
        assert!(l1 < l15 && l15 < l2 && l1 < c1 && l2 < c2);
    }

    #[test]
    fn tint_color_uses_shared_theme_tokens() {
        let dark_full = tint_color(BackgroundStyle::Frosted, true, 1.0);
        assert_eq!(
            (dark_full.R, dark_full.G, dark_full.B, dark_full.A),
            (30, 36, 60, 112)
        );
        let dark_default = tint_color(BackgroundStyle::Frosted, true, 0.78);
        assert_eq!(dark_default.A, 87);

        let light_full = tint_color(BackgroundStyle::Frosted, false, 1.0);
        assert_eq!(
            (light_full.R, light_full.G, light_full.B, light_full.A),
            (244, 245, 250, 123)
        );
        let light_default = tint_color(BackgroundStyle::Frosted, false, 0.78);
        assert_eq!(light_default.A, 96);

        let crystal_dark = tint_color(BackgroundStyle::Crystal, true, 0.78);
        assert_eq!(
            (
                crystal_dark.R,
                crystal_dark.G,
                crystal_dark.B,
                crystal_dark.A
            ),
            (26, 32, 54, 37)
        );
        let crystal_zero = tint_color(BackgroundStyle::Crystal, true, 0.0);
        assert_eq!(crystal_zero.A, 0);

        for (dark, theme) in [(true, ResolvedTheme::Dark), (false, ResolvedTheme::Light)] {
            for opacity in [0.2, 0.78, 1.0] {
                let actual = tint_color(BackgroundStyle::LiquidGlass, dark, opacity);
                let expected = theme.background_tint(BackgroundStyle::LiquidGlass, opacity);
                assert_eq!(
                    (actual.R, actual.G, actual.B, actual.A),
                    (expected.r, expected.g, expected.b, expected.a)
                );
            }
        }
        let liquid_zero = tint_color(BackgroundStyle::LiquidGlass, true, 0.0);
        assert_eq!(liquid_zero.A, 0);
    }

    #[test]
    fn real_glass_guard_allows_paired_reveal_but_blocks_a_lone_backdrop() {
        let _desktop = crate::window::desktop_test_guard();
        use crate::window::{
            DockZPlacement, StackPlacementResult, create_layered_popup, hide_dock_and_glass,
            inspect_dock_stack, place_dock_stack,
        };
        let class = "GlideDock.GuardedGlassTest";
        let instance = register_class(class, Some(glass_wndproc)).unwrap();
        let dock = create_layered_popup(instance, class, "Dock", 2, 2).unwrap();
        let glass = create_layered_popup(instance, class, "Backdrop", 2, 2).unwrap();
        unsafe {
            SetWindowLongPtrW(glass, GWLP_USERDATA, dock.0 as isize);
        }
        for placement in [DockZPlacement::Topmost, DockZPlacement::Normal] {
            crate::window::set_window_visible(glass, true);
            assert!(!unsafe { IsWindowVisible(glass) }.as_bool());
            let result = place_dock_stack(
                dock,
                Some(glass),
                None,
                placement,
                true,
                true,
                &[dock, glass],
            );
            let state = inspect_dock_stack(dock, Some(glass));
            assert_eq!(result, StackPlacementResult::Verified);
            assert!(state.dock_visible && state.glass_visible == Some(true));
            assert_eq!(state.dock_next_is_glass, Some(true));
            hide_dock_and_glass(dock, Some(glass));
        }
        unsafe {
            DestroyWindow(glass).unwrap();
            DestroyWindow(dock).unwrap();
        }
    }
}
