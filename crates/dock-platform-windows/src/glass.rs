//! Windows.UI.Composition host-backdrop window with Direct2D Gaussian blur.
//!
//! A borderless `WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT` window hosts a
//! composition visual whose brush feeds `CreateHostBackdropBrush` through a
//! `CLSID_D2D1GaussianBlur` + `CLSID_D2D1Saturation` effect graph, topped by
//! an acrylic tint brush. Keeping the root visual opaque and scaling only the
//! tint alpha ensures sharp unblurred desktop pixels never bleed through.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;

use dock_core::models::BackgroundStyle;
use dock_core::theme::ResolvedTheme;
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl,
};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBackdropBrush, CompositionBrush, CompositionColorBrush,
    CompositionEffectFactoryLoadStatus, CompositionEffectSourceParameter,
    CompositionRoundedRectangleGeometry, Compositor, ContainerVisual, SpriteVisual,
};
use windows::Win32::Foundation::{
    E_INVALIDARG, E_POINTER, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RPC_E_CHANGED_MODE,
    WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::D2D1_BORDER_MODE_HARD;
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_SATURATION_PROP_SATURATION,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DWMWINDOWATTRIBUTE, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, EndPaint, HGDIOBJ,
    PAINTSTRUCT, RGN_AND, SetWindowRgn,
};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    GRAPHICS_EFFECT_PROPERTY_MAPPING, GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT,
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl,
};
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
    HTTRANSPARENT, IsWindowVisible, MA_NOACTIVATE, PostMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WINDOW_EX_STYLE, WINDOWPOS, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT,
    WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, GUID, HSTRING, IUnknown, Interface, PCWSTR, Result, implement};
use windows_numerics::Vector2;

use crate::window::{register_class, wide};

/// Window class used by the composition backdrop.
pub const GLASS_WINDOW_CLASS: &str = "Glide-Dock.GlassBackdrop";

/// Posted to the dock HWND when the backdrop's Z-order or visibility drifts
/// out of alignment with the dock window.
pub const WM_APP_GLASS_Z_DRIFT: u32 = 0x8000 + 15;

const DWMWA_USE_HOSTBACKDROPBRUSH: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(17);
const DWMWA_BORDER_COLOR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(34);
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
const WS_EX_NOREDIRECTION: WINDOW_EX_STYLE = WINDOW_EX_STYLE(0x0020_0000);
const BACKDROP_SOURCE_NAME: &str = "Backdrop";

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
    /// Native backdrop material style (`Frosted` or `Crystal`).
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

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct GaussianBlurEffect {
    name: HSTRING,
    blur_sigma: f32,
    source: IGraphicsEffectSource,
}

impl IGraphicsEffectSource_Impl for GaussianBlurEffect_Impl {}

impl IGraphicsEffect_Impl for GaussianBlurEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.clone())
    }

    fn SetName(&self, _name: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for GaussianBlurEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1GaussianBlur)
    }

    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        if index.is_null() || mapping.is_null() || name.is_null() {
            return Err(E_POINTER.into());
        }
        let prop_name = String::from_utf16_lossy(unsafe { name.as_wide() });
        let prop_index = match prop_name.as_str() {
            "BlurAmount" | "StandardDeviation" => {
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32
            }
            "Optimization" => D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
            "BorderMode" => D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
            _ => return Err(E_INVALIDARG.into()),
        };
        unsafe {
            *index = prop_index;
            *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
        }
        Ok(())
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(3)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        let boxed = match index {
            0 => PropertyValue::CreateSingle(self.blur_sigma)?,
            1 => PropertyValue::CreateUInt32(D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32)?,
            2 => PropertyValue::CreateUInt32(D2D1_BORDER_MODE_HARD.0 as u32)?,
            _ => return Err(E_INVALIDARG.into()),
        };
        boxed.cast()
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct SaturationEffect {
    name: HSTRING,
    saturation: f32,
    source: IGraphicsEffectSource,
}

impl IGraphicsEffectSource_Impl for SaturationEffect_Impl {}

impl IGraphicsEffect_Impl for SaturationEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.clone())
    }

    fn SetName(&self, _name: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for SaturationEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1Saturation)
    }

    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        if index.is_null() || mapping.is_null() || name.is_null() {
            return Err(E_POINTER.into());
        }
        let prop_name = String::from_utf16_lossy(unsafe { name.as_wide() });
        if prop_name != "Saturation" {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            *index = D2D1_SATURATION_PROP_SATURATION.0 as u32;
            *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
        }
        Ok(())
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(1)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        if index == 0 {
            PropertyValue::CreateSingle(self.saturation)?.cast()
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

/// Computes the Gaussian blur standard deviation matching the 3-pass box blur
/// used by offline preview synthesis (`sigma = sqrt(R * (R + 1))`).
pub(crate) fn blur_sigma_for_style(style: BackgroundStyle, dpi_scale: f32) -> f32 {
    let base = if style.uses_native_backdrop() {
        style.blur_radius_dip()
    } else {
        BackgroundStyle::Frosted.blur_radius_dip()
    };
    let (min_r, max_r) = match style {
        BackgroundStyle::Crystal => (2.0, 24.0),
        _ => (4.0, 48.0),
    };
    let r = (base * dpi_scale.clamp(0.5, 4.0))
        .round()
        .clamp(min_r, max_r);
    (r * (r + 1.0)).sqrt()
}

fn compile_effect_brush(
    compositor: &Compositor,
    effect: &IGraphicsEffect,
    host_brush: &CompositionBackdropBrush,
) -> Option<CompositionBrush> {
    let factory = match compositor.CreateEffectFactory(effect) {
        Ok(factory) => factory,
        Err(error) => {
            tracing::warn!(?error, "CreateEffectFactory failed for glass backdrop");
            return None;
        }
    };
    if let Ok(status) = factory.LoadStatus()
        && status != CompositionEffectFactoryLoadStatus::Success
        && status != CompositionEffectFactoryLoadStatus::Pending
    {
        let extended = factory.ExtendedError().ok();
        tracing::warn!(
            ?status,
            ?extended,
            "composition effect factory did not load cleanly"
        );
        return None;
    }
    let brush = match factory.CreateBrush() {
        Ok(brush) => brush,
        Err(error) => {
            tracing::warn!(?error, "CompositionEffectFactory::CreateBrush failed");
            return None;
        }
    };
    let host_as_brush: CompositionBrush = host_brush.cast().ok()?;
    if let Err(error) =
        brush.SetSourceParameter(&HSTRING::from(BACKDROP_SOURCE_NAME), &host_as_brush)
    {
        tracing::warn!(?error, "SetSourceParameter failed for HostBackdropBrush");
        return None;
    }
    brush.cast().ok()
}

fn create_frosted_brush(
    compositor: &Compositor,
    host_brush: &CompositionBackdropBrush,
    blur_sigma: f32,
    saturation: f32,
) -> Option<CompositionBrush> {
    let source_param =
        CompositionEffectSourceParameter::Create(&HSTRING::from(BACKDROP_SOURCE_NAME)).ok()?;
    let source: IGraphicsEffectSource = source_param.cast().ok()?;
    let blur: IGraphicsEffect = GaussianBlurEffect {
        name: HSTRING::from("Blur"),
        blur_sigma,
        source,
    }
    .into();
    let blur_as_source: IGraphicsEffectSource = blur.cast().ok()?;
    let saturated: IGraphicsEffect = SaturationEffect {
        name: HSTRING::from("Saturation"),
        saturation,
        source: blur_as_source,
    }
    .into();

    if let Some(brush) = compile_effect_brush(compositor, &saturated, host_brush) {
        return Some(brush);
    }

    tracing::warn!("acrylic saturation+blur chain failed; retrying pure Gaussian blur");
    compile_effect_brush(compositor, &blur, host_brush)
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

/// A live host-backdrop glass rectangle.
pub struct GlassBackdrop {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    _root: ContainerVisual,
    _content: ContainerVisual,
    outer_clip_geom: windows::UI::Composition::CompositionRectangleGeometry,
    geometry: CompositionRoundedRectangleGeometry,
    tint: CompositionColorBrush,
    host_brush: CompositionBackdropBrush,
    blur_sigma: f32,
    saturation: f32,
    input_bounds: (u32, u32, u32, Option<u32>),
    backdrop: SpriteVisual,
    _tint_visual: SpriteVisual,
    compositor: Compositor,
    last_spec: Option<GlassSpec>,
}

impl GlassBackdrop {
    /// Creates the glass window and builds its composition tree while keeping
    /// the HWND hidden so callers can commit Dock content and atomically show both.
    pub fn create_hidden(spec: GlassSpec) -> Option<Self> {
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

        let glass = Self::build(hwnd, spec);
        if glass.is_none() {
            tracing::info!("Windows.UI.Composition Gaussian frosted backdrop unavailable");
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        glass
    }

    /// Creates the hidden glass backdrop, attaches it as a Z-order observer
    /// for `dock`, and places it behind `dock` while still hidden.
    pub fn create_hidden_for_dock(dock: HWND, spec: GlassSpec) -> Option<Self> {
        let glass = Self::create_hidden(spec)?;
        glass.set_z_observer(dock);
        glass.place_below(dock);
        Some(glass)
    }

    /// Registers `dock` so `WM_WINDOWPOSCHANGED` on this backdrop posts
    /// [`WM_APP_GLASS_Z_DRIFT`] whenever `glass` drifts out of alignment.
    pub fn set_z_observer(&self, dock: HWND) {
        if crate::window::is_window(self.hwnd) {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, dock.0 as isize);
            }
        }
    }

    /// Creates the glass window. Returns `None` when composition, host
    /// backdrop brushes, or Direct2D Gaussian blur compilation are unavailable;
    /// the caller renders borderless clear glass instead.
    pub fn create(spec: GlassSpec) -> Option<Self> {
        let glass = Self::create_hidden(spec)?;
        glass.set_visible(true);
        Some(glass)
    }

    fn build(hwnd: HWND, spec: GlassSpec) -> Option<Self> {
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
        root.SetRelativeSizeAdjustment(Vector2::new(1.0, 1.0))
            .ok()?;
        // Keep the root visual fully opaque so unblurred background pixels never bleed through.
        root.SetOpacity(1.0).ok()?;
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
        let blur_sigma = blur_sigma_for_style(spec.style, spec.dpi_scale);
        let saturation = spec.style.saturation();
        let Some(frosted_brush) =
            create_frosted_brush(&compositor, &host_brush, blur_sigma, saturation)
        else {
            tracing::warn!("create_frosted_brush failed for glass backdrop");
            return None;
        };

        let backdrop = compositor.CreateSpriteVisual().ok()?;
        backdrop
            .SetRelativeSizeAdjustment(Vector2::new(1.0, 1.0))
            .ok()?;
        backdrop.SetBrush(&frosted_brush).ok()?;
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
            _target: target,
            _root: root,
            _content: content,
            outer_clip_geom,
            geometry,
            tint,
            host_brush,
            blur_sigma,
            saturation,
            input_bounds: (0, 0, 0, None),
            backdrop,
            _tint_visual: tint_visual,
            compositor,
            last_spec: None,
        };
        glass.update_visuals_only(spec);
        glass.last_spec = Some(spec);
        Some(glass)
    }

    /// Probes the HWND, DWM and attached composition tree on shell changes.
    /// Does not depend on visibility, so a parked backdrop can be checked too.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        crate::window::is_window(self.hwnd)
            && unsafe { windows::Win32::Graphics::Dwm::DwmIsCompositionEnabled() }
                .is_ok_and(|enabled| enabled.as_bool())
            && self._target.Root().is_ok()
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

    /// Window handle, for diagnostics.
    #[must_use]
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Shows or hides the backdrop without tearing down the composition tree.
    pub fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    /// Updates bounds, radius, tint, and DPI-scaled blur sigma when `spec`
    /// changed since the previous commit.
    pub fn update(&mut self, spec: GlassSpec) {
        if self.last_spec == Some(spec) {
            return;
        }
        let bounds_changed = self.last_spec.is_none_or(|prev| {
            prev.x != spec.x
                || prev.y != spec.y
                || prev.width != spec.width
                || prev.height != spec.height
        });
        if bounds_changed {
            let width = spec.width.max(1);
            let height = spec.height.max(1);
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    spec.x,
                    spec.y,
                    width as i32,
                    height as i32,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
        }
        self.update_visuals_only(spec);
    }

    /// Updates clip geometry, tint, input region, and DPI blur sigma without
    /// calling `SetWindowPos` (used after [`crate::move_dock_and_glass`]).
    pub fn update_visuals_only(&mut self, spec: GlassSpec) {
        let width = spec.width.max(1);
        let height = spec.height.max(1);
        let visible_h = spec
            .clip_bottom_px
            .map(|clip| clip.min(height))
            .filter(|&clip| clip < height);
        let _ = self.outer_clip_geom.SetSize(Vector2::new(
            width as f32,
            visible_h.unwrap_or(height) as f32,
        ));
        let _ = self
            .geometry
            .SetSize(Vector2::new(width as f32, height as f32));
        let corner = (spec.radius * 2.0).clamp(0.0, width.min(height) as f32);
        self.clip_input_bounds(width, height, corner.ceil() as u32, visible_h);
        let _ = self
            .geometry
            .SetCornerRadius(Vector2::new(corner / 2.0, corner / 2.0));
        let _ = self
            .tint
            .SetColor(tint_color(spec.style, spec.dark, spec.opacity));
        let _ = self._root.SetOpacity(1.0);

        let next_sigma = blur_sigma_for_style(spec.style, spec.dpi_scale);
        let next_saturation = spec.style.saturation();
        if ((next_sigma - self.blur_sigma).abs() > 0.25
            || (next_saturation - self.saturation).abs() > 0.01)
            && let Some(brush) = create_frosted_brush(
                &self.compositor,
                &self.host_brush,
                next_sigma,
                next_saturation,
            )
        {
            let _ = self.backdrop.SetBrush(&brush);
            self.blur_sigma = next_sigma;
            self.saturation = next_saturation;
        }
        self.last_spec = Some(spec);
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
    ) {
        let region_diameter = diameter.saturating_sub(6);
        let key = (width, height, region_diameter, visible_height);
        if self.input_bounds == key {
            return;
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
                    if !clip.is_invalid() {
                        let _ = CombineRgn(Some(region), Some(region), Some(clip), RGN_AND);
                        let _ = DeleteObject(HGDIOBJ(clip.0));
                    }
                }
                if SetWindowRgn(self.hwnd, Some(region), false) == 0 {
                    let _ = DeleteObject(HGDIOBJ(region.0));
                } else {
                    self.input_bounds = key;
                }
            }
        }
    }

    /// Forces DWM to process pending composition changes before returning.
    pub fn flush(&self) {
        unsafe {
            let _ = DwmFlush();
        }
    }

    /// Places the backdrop immediately below the layered dock window.
    pub fn place_below(&self, dock: HWND) {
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
}

impl Drop for GlassBackdrop {
    fn drop(&mut self) {
        // Detach the composition target before its HWND disappears.
        let _ = self
            ._target
            .SetRoot(None::<&windows::UI::Composition::Visual>);
        if !self.hwnd.is_invalid() {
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
    use windows::Foundation::PropertyType;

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
            let Some(mut backdrop) = GlassBackdrop::create_hidden(GlassSpec { dark, ..base })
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
    }

    #[test]
    fn real_glass_guard_allows_paired_reveal_but_blocks_a_lone_backdrop() {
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

    #[implement(IGraphicsEffectSource)]
    struct DummySource;

    impl IGraphicsEffectSource_Impl for DummySource_Impl {}

    #[test]
    fn interop_effects_expose_expected_d2d_ids_and_properties() {
        let dummy_source: IGraphicsEffectSource = DummySource.into();

        let blur_interop: IGraphicsEffectD2D1Interop = GaussianBlurEffect {
            name: HSTRING::from("Blur"),
            blur_sigma: 18.5,
            source: dummy_source,
        }
        .into();

        unsafe {
            assert_eq!(
                blur_interop.GetEffectId().expect("blur id"),
                CLSID_D2D1GaussianBlur
            );
            assert_eq!(blur_interop.GetPropertyCount().expect("prop count"), 3);
            assert_eq!(blur_interop.GetSourceCount().expect("src count"), 1);

            let p0 = blur_interop.GetProperty(0).expect("sigma");
            assert_eq!(p0.Type().expect("type"), PropertyType::Single);
            assert!((p0.GetSingle().expect("val") - 18.5).abs() < 1e-4);

            let p1 = blur_interop.GetProperty(1).expect("opt");
            assert_eq!(p1.Type().expect("type"), PropertyType::UInt32);
            assert_eq!(
                p1.GetUInt32().expect("val"),
                D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32
            );

            let p2 = blur_interop.GetProperty(2).expect("border");
            assert_eq!(p2.Type().expect("type"), PropertyType::UInt32);
            assert_eq!(p2.GetUInt32().expect("val"), D2D1_BORDER_MODE_HARD.0 as u32);
        }

        let blur_as_source: IGraphicsEffectSource = blur_interop.cast().expect("source");
        let sat_interop: IGraphicsEffectD2D1Interop = SaturationEffect {
            name: HSTRING::from("Sat"),
            saturation: BackgroundStyle::Frosted.saturation(),
            source: blur_as_source,
        }
        .into();

        unsafe {
            assert_eq!(
                sat_interop.GetEffectId().expect("sat id"),
                CLSID_D2D1Saturation
            );
            assert_eq!(sat_interop.GetPropertyCount().expect("prop count"), 1);
            assert_eq!(sat_interop.GetSourceCount().expect("src count"), 1);
            let p0 = sat_interop.GetProperty(0).expect("sat");
            assert_eq!(p0.Type().expect("type"), PropertyType::Single);
            assert!(
                (p0.GetSingle().expect("val") - BackgroundStyle::Frosted.saturation()).abs() < 1e-4
            );
        }
    }
}
