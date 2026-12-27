//! Windows.UI.Composition host-backdrop window with Direct2D Gaussian blur.
//!
//! A borderless `WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT` window hosts a
//! composition visual whose brush feeds `CreateHostBackdropBrush` through a
//! `CLSID_D2D1GaussianBlur` + `CLSID_D2D1Saturation` effect graph, topped by
//! an acrylic tint brush. Liquid Glass mixes the live scene with this filtered
//! layer because even a zero-radius host brush can already be blurred by DWM.

mod desktop_lens;

#[cfg(test)]
use desktop_lens::collect_backdrop_sources;
use desktop_lens::{LiveLens, collect_backdrop_sources_report};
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
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BORDER_MODE_HARD, D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1ColorMatrix, CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation,
    D2D1_COLORMATRIX_PROP_ALPHA_MODE, D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT,
    D2D1_COLORMATRIX_PROP_COLOR_MATRIX, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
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
use windows::Win32::System::Com::CoIncrementMTAUsage;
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

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct ColorMatrixEffect {
    name: HSTRING,
    matrix: [f32; 20],
    source: IGraphicsEffectSource,
}

impl IGraphicsEffectSource_Impl for ColorMatrixEffect_Impl {}

impl IGraphicsEffect_Impl for ColorMatrixEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.clone())
    }

    fn SetName(&self, _name: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for ColorMatrixEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1ColorMatrix)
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
            "ColorMatrix" => D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32,
            "AlphaMode" => D2D1_COLORMATRIX_PROP_ALPHA_MODE.0 as u32,
            "ClampOutput" => D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT.0 as u32,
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
            0 => PropertyValue::CreateSingleArray(&self.matrix)?,
            1 => PropertyValue::CreateUInt32(D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED.0 as u32)?,
            2 => PropertyValue::CreateBoolean(true)?,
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

fn liquid_vibrancy_matrix(dark: bool) -> [f32; 20] {
    // Approximate the wallpaper renderer's faint reflected light without
    // lifting the white point past the display range.
    let (scale, offset) = if dark { (0.95, 0.05) } else { (0.96, 0.04) };
    [
        scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, 1.0,
        offset, offset, offset, 0.0,
    ]
}

/// Computes the Gaussian blur standard deviation matching the 3-pass box blur
/// used by offline preview synthesis (`sigma = sqrt(R * (R + 1))`), except
/// `LiquidGlass`, which stays deliberately crisp for live window fallback.
pub(crate) fn blur_sigma_for_style(style: BackgroundStyle, dpi_scale: f32) -> f32 {
    let scale = dpi_scale.clamp(0.5, 4.0);
    if style == BackgroundStyle::LiquidGlass {
        let r = style.blur_radius_dip() * scale;
        return (r * (r + 1.0)).sqrt().max(1.0);
    }
    let base = if style.uses_native_backdrop() {
        style.blur_radius_dip()
    } else {
        BackgroundStyle::Frosted.blur_radius_dip()
    };
    let (min_r, max_r) = match style {
        BackgroundStyle::Crystal => (2.0, 24.0),
        _ => (4.0, 48.0),
    };
    let r = (base * scale).round().clamp(min_r, max_r);
    (r * (r + 1.0)).sqrt()
}

fn compile_effect_brush(
    compositor: &Compositor,
    effect: &IGraphicsEffect,
    sources: &[(&str, &CompositionBrush)],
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
    for &(name, source) in sources {
        if let Err(error) = brush.SetSourceParameter(&HSTRING::from(name), source) {
            tracing::warn!(?error, name, "SetSourceParameter failed for glass backdrop");
            return None;
        }
    }
    brush.cast().ok()
}

fn create_frosted_brush(
    compositor: &Compositor,
    host_brush: &CompositionBackdropBrush,
    blur_sigma: f32,
    saturation: f32,
) -> Option<CompositionBrush> {
    let host_as_brush: CompositionBrush = host_brush.cast().ok()?;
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

    if let Some(brush) = compile_effect_brush(
        compositor,
        &saturated,
        &[(BACKDROP_SOURCE_NAME, &host_as_brush)],
    ) {
        return Some(brush);
    }

    tracing::warn!("acrylic saturation+blur chain failed; retrying pure Gaussian blur");
    compile_effect_brush(compositor, &blur, &[(BACKDROP_SOURCE_NAME, &host_as_brush)])
}

fn create_liquid_core_brush(
    compositor: &Compositor,
    host_brush: &CompositionBackdropBrush,
    blur_sigma: f32,
    saturation: f32,
    dark: bool,
) -> Option<CompositionBrush> {
    let host_as_brush: CompositionBrush = host_brush.cast().ok()?;
    let source_param =
        CompositionEffectSourceParameter::Create(&HSTRING::from(BACKDROP_SOURCE_NAME)).ok()?;
    let source: IGraphicsEffectSource = source_param.cast().ok()?;
    let blur: IGraphicsEffect = GaussianBlurEffect {
        name: HSTRING::from("LiquidBlur"),
        blur_sigma,
        source,
    }
    .into();
    let blur_as_source: IGraphicsEffectSource = blur.cast().ok()?;
    let saturated: IGraphicsEffect = SaturationEffect {
        name: HSTRING::from("LiquidSaturation"),
        saturation,
        source: blur_as_source,
    }
    .into();
    let saturated_as_source: IGraphicsEffectSource = saturated.cast().ok()?;
    let vibrant: IGraphicsEffect = ColorMatrixEffect {
        name: HSTRING::from("LiquidVibrancy"),
        matrix: liquid_vibrancy_matrix(dark),
        source: saturated_as_source,
    }
    .into();

    if let Some(brush) = compile_effect_brush(
        compositor,
        &vibrant,
        &[(BACKDROP_SOURCE_NAME, &host_as_brush)],
    ) {
        return Some(brush);
    }

    tracing::warn!("liquid vibrancy color-matrix chain failed; retrying saturation+blur");
    create_frosted_brush(compositor, host_brush, blur_sigma, saturation)
}

fn build_backdrop_brush(
    compositor: &Compositor,
    host_brush: &CompositionBackdropBrush,
    spec: GlassSpec,
    blur_sigma: f32,
    saturation: f32,
) -> Option<CompositionBrush> {
    if spec.style == BackgroundStyle::LiquidGlass {
        create_liquid_core_brush(compositor, host_brush, blur_sigma, saturation, spec.dark)
    } else {
        create_frosted_brush(compositor, host_brush, blur_sigma, saturation)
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

/// A live host-backdrop glass rectangle.
pub struct GlassBackdrop {
    hwnd: HWND,
    _target: Option<DesktopWindowTarget>,
    _root: ContainerVisual,
    _content: ContainerVisual,
    outer_clip_geom: windows::UI::Composition::CompositionRectangleGeometry,
    geometry: CompositionRoundedRectangleGeometry,
    tint: CompositionColorBrush,
    host_brush: CompositionBackdropBrush,
    blur_sigma: f32,
    saturation: f32,
    style: BackgroundStyle,
    dark: bool,
    last_corner: f32,
    lens_enabled: bool,
    lens_allow_windows: bool,
    lens_excluded: Vec<HWND>,
    lens_scan_bounds: Option<windows::Win32::Foundation::RECT>,
    cached_lens_sources: Vec<desktop_lens::BackdropSource>,
    last_lens_meta: Option<(bool, usize, bool, usize)>,
    live_lens: Option<LiveLens>,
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
        if glass.is_none() && crate::window::is_window(hwnd) {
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
        let Some(core_brush) =
            build_backdrop_brush(&compositor, &host_brush, spec, blur_sigma, saturation)
        else {
            tracing::warn!("build_backdrop_brush failed for glass backdrop");
            return None;
        };

        let backdrop = compositor.CreateSpriteVisual().ok()?;
        backdrop
            .SetRelativeSizeAdjustment(Vector2::new(1.0, 1.0))
            .ok()?;
        backdrop.SetBrush(&core_brush).ok()?;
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
            _target: Some(target),
            _root: root,
            _content: content,
            outer_clip_geom,
            geometry,
            tint,
            host_brush,
            blur_sigma,
            saturation,
            style: spec.style,
            dark: spec.dark,
            last_corner: -1.0,
            lens_enabled: false,
            lens_allow_windows: false,
            lens_excluded: Vec::new(),
            lens_scan_bounds: None,
            cached_lens_sources: Vec::new(),
            last_lens_meta: None,
            live_lens: None,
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
        self.style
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
    pub fn update(&mut self, spec: GlassSpec) -> bool {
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

    /// Updates animated bounds (moving/resizing the glass HWND without
    /// touching the main dock HWND) while reusing cached backdrop sources when
    /// they already cover the scan bounds.
    pub fn update_animated_bounds(&mut self, spec: GlassSpec) -> bool {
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
        let prev = self.last_spec.take();
        if let Err(error) = self.commit_visuals(prev, spec) {
            tracing::warn!(%error, "could not update animated glass composition");
            return false;
        }
        self.last_spec = Some(spec);
        if self.can_reuse_cached_lens_sources(spec) {
            self.update_live_lens_cached(spec);
        } else {
            self.update_live_lens(spec);
        }
        true
    }

    /// Applies visual changes after a paired window move. A partial update
    /// invalidates all cached properties so the next attempt repairs them.
    pub fn update_visuals_only(&mut self, spec: GlassSpec) -> bool {
        if self.last_spec == Some(spec) {
            return true;
        }
        let prev = self.last_spec.take();
        if let Err(error) = self.commit_visuals(prev, spec) {
            tracing::warn!(%error, "could not update glass composition");
            return false;
        }
        self.last_spec = Some(spec);
        let bounds_only = prev.is_some_and(|p| {
            (p.style, p.dark, p.opacity, p.dpi_scale, p.radius)
                == (
                    spec.style,
                    spec.dark,
                    spec.opacity,
                    spec.dpi_scale,
                    spec.radius,
                )
        });
        if bounds_only && self.can_reuse_cached_lens_sources(spec) {
            self.update_live_lens_cached(spec);
        } else {
            self.update_live_lens(spec);
        }
        true
    }

    fn can_reuse_cached_lens_sources(&self, spec: GlassSpec) -> bool {
        !self.cached_lens_sources.is_empty()
            && self.lens_scan_bounds.is_some_and(|bounds| {
                spec.x >= bounds.left
                    && spec.y >= bounds.top
                    && spec.x + spec.width as i32 <= bounds.right
                    && spec.y + spec.height as i32 <= bounds.bottom
            })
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
            self.geometry
                .SetSize(Vector2::new(width as f32, height as f32))?;
        }
        let corner = (spec.radius * 2.0).clamp(0.0, width.min(height) as f32);
        if (resized || clipped || rounded)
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
            self._root
                .SetOpacity(backdrop_opacity(spec.style, spec.opacity))?;
        }
        let sigma = blur_sigma_for_style(spec.style, spec.dpi_scale);
        let saturation = spec.style.saturation();
        if self.style != spec.style
            || (spec.style == BackgroundStyle::LiquidGlass && self.dark != spec.dark)
            || (sigma - self.blur_sigma).abs() > 0.25
            || (saturation - self.saturation).abs() > 0.01
        {
            let core =
                build_backdrop_brush(&self.compositor, &self.host_brush, spec, sigma, saturation)
                    .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
            self.backdrop.SetBrush(&core)?;
            self.blur_sigma = sigma;
            self.saturation = saturation;
            self.style = spec.style;
            self.dark = spec.dark;
        }
        Ok(())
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

    /// Updates live DWM thumbnail refraction behind the glass window across
    /// desktop and (when `allow_windows` is `true`) ordinary top-level windows.
    /// When `scan_bounds` covers the dock's maximum stretch range, subsequent
    /// animated width changes reuse the cached window list without re-running `EnumWindows`.
    pub fn sync_live_lens(
        &mut self,
        allow_windows: bool,
        excluded: &[HWND],
        scan_bounds: Option<windows::Win32::Foundation::RECT>,
    ) {
        if self.style != BackgroundStyle::LiquidGlass {
            self.clear_live_lens();
            return;
        }
        self.lens_enabled = true;
        self.lens_allow_windows = allow_windows;
        self.lens_excluded.clear();
        self.lens_excluded.extend_from_slice(excluded);
        self.lens_scan_bounds = scan_bounds;
        if let Some(spec) = self.last_spec {
            self.update_live_lens(spec);
        }
    }

    /// Detaches all live DWM thumbnails while leaving the native glass intact.
    pub fn clear_live_lens(&mut self) {
        crate::tracker::clear_lens_watch(self.hwnd);
        self.lens_enabled = false;
        self.lens_scan_bounds = None;
        self.cached_lens_sources.clear();
        self.last_lens_meta = None;
        self.live_lens = None;
    }

    fn update_live_lens(&mut self, spec: GlassSpec) {
        if !self.lens_enabled
            || spec.style != BackgroundStyle::LiquidGlass
            || spec.opacity <= 0.0
            || spec.clip_bottom_px == Some(0)
        {
            crate::tracker::clear_lens_watch(self.hwnd);
            self.cached_lens_sources.clear();
            self.last_lens_meta = None;
            self.live_lens = None;
            return;
        }
        let scan = collect_backdrop_sources_report(
            self.hwnd,
            spec,
            self.lens_allow_windows,
            &self.lens_excluded,
            self.lens_scan_bounds,
        );
        let watch_rect = self
            .lens_scan_bounds
            .unwrap_or(windows::Win32::Foundation::RECT {
                left: spec.x,
                top: spec.y,
                right: spec.x + spec.width as i32,
                bottom: spec.y + spec.height as i32,
            });
        crate::tracker::watch_lens(
            self.hwnd,
            watch_rect,
            scan.sources
                .iter()
                .filter(|s| !s.is_desktop)
                .map(|s| s.hwnd),
        );
        self.cached_lens_sources = scan.sources;
        self.last_lens_meta = Some((
            scan.seen_glass,
            scan.visited,
            scan.fully_covered,
            scan.skipped_desktop_class,
        ));
        self.update_live_lens_cached(spec);
    }

    fn update_live_lens_cached(&mut self, spec: GlassSpec) {
        if !self.lens_enabled
            || spec.style != BackgroundStyle::LiquidGlass
            || spec.opacity <= 0.0
            || spec.clip_bottom_px == Some(0)
        {
            crate::tracker::clear_lens_watch(self.hwnd);
            self.live_lens = None;
            return;
        }
        let meta = self.last_lens_meta.map(|(seen, vis, full, skipped)| {
            (seen, vis, full, skipped, self.lens_excluded.as_slice())
        });
        let lens = self.live_lens.get_or_insert_with(LiveLens::new);
        lens.update(self.hwnd, spec, &self.cached_lens_sources, meta);
    }

    #[cfg(test)]
    fn update_live_lens_with_sources(
        &mut self,
        spec: GlassSpec,
        sources: Vec<desktop_lens::BackdropSource>,
    ) {
        self.lens_enabled = true;
        let lens = self.live_lens.get_or_insert_with(LiveLens::new);
        lens.update(self.hwnd, spec, &sources, None);
    }
}

impl Drop for GlassBackdrop {
    fn drop(&mut self) {
        crate::tracker::clear_lens_watch(self.hwnd);
        self.live_lens = None;
        // Detach and close the composition target and compositor before the
        // HWND disappears so DComp tears down cleanly before reuse.
        if let Some(target) = self._target.take() {
            let _ = target.SetRoot(None::<&windows::UI::Composition::Visual>);
            let _ = target.Close();
        }
        let _ = self.compositor.Close();
        if !self.hwnd.is_invalid() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// DWM can remove almost all fine detail before our own blur runs. Keep
/// most of the desktop visible through the center of the lens.
/// The specular rim and icons are on the separate foreground HWND.
fn backdrop_opacity(style: BackgroundStyle, opacity: f32) -> f32 {
    if style == BackgroundStyle::LiquidGlass {
        0.44 * opacity.clamp(0.0, 1.0).sqrt()
    } else {
        1.0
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

        let l1 = blur_sigma_for_style(BackgroundStyle::LiquidGlass, 1.0);
        let l15 = blur_sigma_for_style(BackgroundStyle::LiquidGlass, 1.5);
        let l2 = blur_sigma_for_style(BackgroundStyle::LiquidGlass, 2.0);
        assert!((l1 - 2.0_f32.sqrt()).abs() < 0.01);
        assert!((l15 - 3.75_f32.sqrt()).abs() < 0.01);
        assert!((l2 - 6.0_f32.sqrt()).abs() < 0.01);
        assert!(l1 < l15 && l15 < l2 && l1 < c1 && l2 < c2);
    }

    #[test]
    fn only_the_live_lens_admits_unfiltered_detail() {
        let liquid = BackgroundStyle::LiquidGlass;
        assert_eq!(backdrop_opacity(liquid, 0.0), 0.0);
        let low = backdrop_opacity(liquid, 0.2);
        let high = backdrop_opacity(liquid, 0.78);
        assert!((0.15..0.25).contains(&low));
        assert!(low < high && high < backdrop_opacity(liquid, 1.0));
        assert!(backdrop_opacity(liquid, 1.0) < 0.5);
        for style in [BackgroundStyle::Frosted, BackgroundStyle::Crystal] {
            assert_eq!(backdrop_opacity(style, 0.2), 1.0);
        }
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

        let liquid_dark = tint_color(BackgroundStyle::LiquidGlass, true, 0.78);
        assert_eq!(
            (liquid_dark.R, liquid_dark.G, liquid_dark.B, liquid_dark.A),
            (13, 18, 28, 25)
        );
        let liquid_light = tint_color(BackgroundStyle::LiquidGlass, false, 0.78);
        assert_eq!(
            (
                liquid_light.R,
                liquid_light.G,
                liquid_light.B,
                liquid_light.A
            ),
            (255, 255, 255, 37)
        );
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

        let matrix_interop: IGraphicsEffectD2D1Interop = ColorMatrixEffect {
            name: HSTRING::from("Vibrancy"),
            matrix: liquid_vibrancy_matrix(true),
            source: DummySource.into(),
        }
        .into();
        unsafe {
            assert_eq!(
                matrix_interop.GetEffectId().expect("matrix id"),
                CLSID_D2D1ColorMatrix
            );
            assert_eq!(matrix_interop.GetPropertyCount().expect("prop count"), 3);
            assert_eq!(matrix_interop.GetSourceCount().expect("src count"), 1);
            let p0 = matrix_interop.GetProperty(0).expect("matrix");
            assert_eq!(p0.Type().expect("type"), PropertyType::SingleArray);
            let mut arr = windows::core::Array::new();
            p0.GetSingleArray(&mut arr).expect("matrix values");
            assert_eq!(arr.len(), 20);
            assert!((arr[0] + arr[16] - 1.0).abs() < 1e-4);
            let p1 = matrix_interop.GetProperty(1).expect("alpha mode");
            assert_eq!(p1.Type().expect("type"), PropertyType::UInt32);
            let p2 = matrix_interop.GetProperty(2).expect("clamp");
            assert_eq!(p2.Type().expect("type"), PropertyType::Boolean);
            assert!(p2.GetBoolean().expect("clamp true"));
        }
    }

    #[test]
    #[ignore = "live DWM visual probe for dual-clarity Liquid Glass"]
    fn probe_live_dwm_liquid_glass_dual_clarity() {
        let _desktop = crate::window::desktop_test_guard();
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        // Screen DC samples use device pixels. Avoid virtualized coordinates
        // when probing a monitor that isn't at 100% scaling.
        let previous_dpi =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
            CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, FillRect, GetDC, ReleaseDC,
            SRCCOPY, SelectObject, UpdateWindow,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetWindowRect, HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW,
            SWP_SHOWWINDOW, TranslateMessage,
        };

        unsafe extern "system" fn stripe_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_PAINT {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                let cyan = unsafe {
                    CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00_EB_B4_10))
                };
                let orange = unsafe {
                    CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00_20_78_F5))
                };
                let dark = unsafe {
                    CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00_28_18_14))
                };
                let yellow = unsafe {
                    CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00_40_E0_F8))
                };
                let mut rc = RECT::default();
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc)
                };
                let mx = rc.right / 2;
                let my = rc.bottom / 2;
                unsafe {
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            left: 0,
                            top: 0,
                            right: mx,
                            bottom: my,
                        },
                        cyan,
                    );
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            left: mx,
                            top: 0,
                            right: rc.right,
                            bottom: my,
                        },
                        orange,
                    );
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            left: 0,
                            top: my,
                            right: mx,
                            bottom: rc.bottom,
                        },
                        dark,
                    );
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            left: mx,
                            top: my,
                            right: rc.right,
                            bottom: rc.bottom,
                        },
                        yellow,
                    );
                    // A narrow stripe 9..29 px below the top of the glass.
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            left: 124,
                            top: 69,
                            right: 184,
                            bottom: 89,
                        },
                        dark,
                    );
                    let _ = DeleteObject(HGDIOBJ(cyan.0));
                    let _ = DeleteObject(HGDIOBJ(orange.0));
                    let _ = DeleteObject(HGDIOBJ(dark.0));
                    let _ = DeleteObject(HGDIOBJ(yellow.0));
                    let _ = EndPaint(hwnd, &ps);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let class = "GlideDock.LiquidGlassDualProbeBg";
        let instance = register_class(class, Some(stripe_wndproc)).expect("register");
        let bg_class = wide(class);
        let bg_title = wide("ProbeBg");
        let bx = 240i32;
        let by = 180i32;
        let bw = 600i32;
        let bh = 200i32;
        let bg_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR::from_raw(bg_class.as_ptr()),
                PCWSTR::from_raw(bg_title.as_ptr()),
                WS_POPUP,
                bx,
                by,
                bw,
                bh,
                None,
                None,
                Some(instance),
                None,
            )
            .expect("bg hwnd")
        };

        let gx = bx + 100;
        let gy = by + 60;
        let gw = 400u32;
        let gh = 80u32;
        let spec = GlassSpec {
            x: gx,
            y: gy,
            width: gw,
            height: gh,
            radius: 24.0,
            style: BackgroundStyle::LiquidGlass,
            dark: true,
            opacity: 0.78,
            dpi_scale: 1.0,
            clip_bottom_px: None,
        };
        let mut glass = GlassBackdrop::create_hidden(spec).expect("liquid glass backdrop");
        println!("is_valid={}", glass.is_valid());

        unsafe {
            let _ = SetWindowPos(
                bg_hwnd,
                Some(HWND_TOPMOST),
                bx,
                by,
                bw,
                bh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(bg_hwnd), None, false);
            let _ = UpdateWindow(bg_hwnd);
            let _ = SetWindowPos(
                glass.hwnd(),
                Some(HWND_TOPMOST),
                gx,
                gy,
                gw as i32,
                gh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }

        let mut bg_rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(bg_hwnd, &mut bg_rect);
        }
        let bg_source = desktop_lens::BackdropSource {
            hwnd: bg_hwnd,
            visible_rect: bg_rect,
            window_rect: bg_rect,
            policy: desktop_lens::SourcePolicy::Refract,
            is_desktop: true,
        };
        glass.update_live_lens_with_sources(spec, vec![bg_source]);
        assert!(
            glass
                .live_lens
                .as_ref()
                .is_some_and(|l| l.handle_count() > 0)
        );
        let pump = || unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        };
        for _ in 0..8 {
            pump();
            glass.flush();
            std::thread::sleep(std::time::Duration::from_millis(40));
        }

        let mut br = RECT::default();
        let mut gr = RECT::default();
        unsafe {
            let _ = GetWindowRect(bg_hwnd, &mut br);
            let _ = GetWindowRect(glass.hwnd(), &mut gr);
        }
        let cw = (gr.right - gr.left).max(1) as u32;
        let ch = (gr.bottom - gr.top).max(1) as u32;
        println!(
            "bg_rect=({}, {}, {}x{}) glass_rect=({}, {}, {}x{})",
            br.left,
            br.top,
            br.right - br.left,
            br.bottom - br.top,
            gr.left,
            gr.top,
            cw,
            ch
        );
        let snap = crate::window::inspect_dock_stack(glass.hwnd(), Some(bg_hwnd));
        println!("stack_snapshot={snap:?}");

        let px_at = |x: u32, y: u32| -> (u8, u8, u8) {
            let mut bits_local = ptr::null_mut();
            let bmi_local = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: cw as i32,
                    biHeight: -(ch as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let screen = unsafe { GetDC(None) };
            let dc = unsafe { CreateCompatibleDC(Some(screen)) };
            let dib_l = unsafe {
                CreateDIBSection(
                    Some(dc),
                    &bmi_local,
                    DIB_RGB_COLORS,
                    &mut bits_local,
                    None,
                    0,
                )
                .expect("dib")
            };
            let old_l = unsafe { SelectObject(dc, HGDIOBJ(dib_l.0)) };
            let _ = unsafe {
                BitBlt(
                    dc,
                    0,
                    0,
                    cw as i32,
                    ch as i32,
                    Some(screen),
                    gr.left,
                    gr.top,
                    SRCCOPY,
                )
            };
            let rgb = if !bits_local.is_null() {
                let slice = unsafe {
                    std::slice::from_raw_parts(bits_local as *const u8, (cw * ch * 4) as usize)
                };
                let i = ((y.min(ch - 1) * cw + x.min(cw - 1)) * 4) as usize;
                (slice[i + 2], slice[i + 1], slice[i])
            } else {
                (0, 0, 0)
            };
            unsafe {
                let _ = SelectObject(dc, old_l);
                let _ = DeleteObject(HGDIOBJ(dib_l.0));
                let _ = DeleteDC(dc);
                let _ = ReleaseDC(None, screen);
            }
            rgb
        };
        println!(
            "dual_clarity samples: tl={:?} tr={:?} br={:?} mid={:?}",
            px_at(cw / 8, 4),
            px_at(cw * 7 / 8, 4),
            px_at(cw * 7 / 8, ch - 5),
            px_at(cw / 2, ch / 2)
        );
        let contrast = || {
            let left = px_at(cw / 2 - 3, ch / 4);
            let right = px_at(cw / 2 + 2, ch / 4);
            i32::from(right.0) - i32::from(left.0)
        };
        // Compare the same red-channel step at the default and low opacity
        // against an unobstructed control. Only the test pattern is sampled.
        let default_step = contrast();
        let rim_profile = || [1, 5, 10, 15, 20, 35, 69, 75, 78].map(|y| px_at(cw / 8, y).2);
        println!("rim profile {:?}", rim_profile());
        let mut sample_step = |opacity| {
            let updated = GlassSpec { opacity, ..spec };
            assert!(glass.update(updated));
            glass.update_live_lens_with_sources(updated, vec![bg_source]);
            for _ in 0..5 {
                pump();
                glass.flush();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            contrast()
        };
        let low_step = sample_step(0.2);
        println!("low opacity rim profile {:?}", rim_profile());
        let refracted = px_at(cw / 8, 1).2;
        let core = px_at(cw / 8, 35).2;
        let unfiltered = sample_step(0.0);
        println!("contrast: default={default_step} low={low_step} control={unfiltered}");
        // Now compare Frosted control on the exact same HWND:
        glass.update(GlassSpec {
            style: BackgroundStyle::Frosted,
            ..spec
        });
        for _ in 0..6 {
            pump();
            glass.flush();
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        println!(
            "frosted control:      tl={:?} tr={:?} br={:?} mid={:?}",
            px_at(cw / 8, 4),
            px_at(cw * 7 / 8, 4),
            px_at(cw * 7 / 8, ch - 5),
            px_at(cw / 2, ch / 2)
        );
        let frosted_step = contrast();
        assert!(glass.live_lens.is_none());
        unsafe {
            drop(glass);
            let _ = DestroyWindow(bg_hwnd);
            pump();
            let _ = DwmFlush();
            let _ = SetThreadDpiAwarenessContext(previous_dpi);
        }
        assert!(
            core.saturating_sub(refracted) > 70,
            "desktop stripe missing on the rim (core={core} refracted={refracted})"
        );
        assert!(unfiltered > 200, "test pattern obscured");
        assert!(
            low_step * 3 > unfiltered * 2,
            "live lens lost too much detail"
        );
        assert!(low_step >= default_step && default_step > frosted_step);
    }

    #[test]
    #[ignore = "live DWM multi-source probe for side-by-side windows"]
    fn probe_live_dwm_multi_source_window_and_desktop() {
        let _desktop = crate::window::desktop_test_guard();
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
            CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, FillRect, GetDC, ReleaseDC,
            SRCCOPY, SelectObject, UpdateWindow,
        };
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetWindowRect, HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW,
            SWP_SHOWWINDOW, TranslateMessage,
        };

        unsafe extern "system" fn left_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_PAINT {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                let brush = unsafe {
                    CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00_F0_30_10))
                };
                let mut rc = RECT::default();
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc)
                };
                unsafe {
                    let _ = FillRect(hdc, &rc, brush);
                    // A one-pixel black frame and an interior text-like mark.
                    let ink = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0));
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            top: rc.bottom - 1,
                            ..rc
                        },
                        ink,
                    );
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            left: 150,
                            top: rc.bottom - 9,
                            bottom: rc.bottom - 6,
                            ..rc
                        },
                        ink,
                    );
                    let _ = DeleteObject(HGDIOBJ(ink.0));
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                    let _ = EndPaint(hwnd, &ps);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        unsafe extern "system" fn right_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_PAINT {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                let brush = unsafe {
                    CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00_18_20_F5))
                };
                let mut rc = RECT::default();
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc)
                };
                unsafe {
                    let _ = FillRect(hdc, &rc, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                    let _ = EndPaint(hwnd, &ps);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let previous_dpi =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let left_class = "GlideDock.MultiProbeLeft";
        let right_class = "GlideDock.MultiProbeRight";
        let left_inst = register_class(left_class, Some(left_wndproc)).expect("left class");
        let right_inst = register_class(right_class, Some(right_wndproc)).expect("right class");
        let left_cls = wide(left_class);
        let right_cls = wide(right_class);
        let title = wide("MultiProbe");

        let x = 220i32;
        let y = 200i32;
        let half_w = 220i32;
        let h = 120i32;

        // Omit WS_EX_TOOLWINDOW so collect_backdrop_sources treats both as ordinary windows.
        let left_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                PCWSTR::from_raw(left_cls.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                WS_POPUP,
                x,
                y,
                half_w,
                h,
                None,
                None,
                Some(left_inst),
                None,
            )
            .expect("left hwnd")
        };
        let right_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                PCWSTR::from_raw(right_cls.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                WS_POPUP,
                x + half_w,
                y,
                half_w,
                h,
                None,
                None,
                Some(right_inst),
                None,
            )
            .expect("right hwnd")
        };

        let spec = GlassSpec {
            x: x + 20,
            y: y + 20,
            width: 400,
            height: 80,
            radius: 28.0,
            style: BackgroundStyle::LiquidGlass,
            dark: true,
            opacity: 0.25,
            dpi_scale: 1.0,
            clip_bottom_px: None,
        };
        let mut glass = GlassBackdrop::create_hidden(spec).expect("glass");

        unsafe {
            // Place in reverse Z-order using HWND_TOPMOST so all three occupy the
            // same band with no existing desktop window sandwiched between them.
            let r1 = SetWindowPos(
                right_hwnd,
                Some(HWND_TOPMOST),
                x + half_w,
                y,
                half_w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let r2 = SetWindowPos(
                left_hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                half_w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let r3 = SetWindowPos(
                glass.hwnd(),
                Some(HWND_TOPMOST),
                spec.x,
                spec.y,
                spec.width as i32,
                spec.height as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            assert!(
                r1.is_ok() && r2.is_ok() && r3.is_ok(),
                "SetWindowPos failed: {r1:?} {r2:?} {r3:?}"
            );
            for hwnd in [left_hwnd, right_hwnd] {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                let _ = UpdateWindow(hwnd);
            }
        }

        let fallback_sources = collect_backdrop_sources(glass.hwnd(), spec, false, &[]);
        for expected in [left_hwnd, right_hwnd] {
            let src = fallback_sources
                .iter()
                .find(|s| s.hwnd == expected)
                .expect("ordinary window should be collected when allow_windows=false");
            assert_eq!(src.policy, desktop_lens::SourcePolicy::Fallback);
        }

        let refract_sources = collect_backdrop_sources(glass.hwnd(), spec, true, &[]);
        for expected in [left_hwnd, right_hwnd] {
            let src = refract_sources.iter().find(|s| s.hwnd == expected);
            assert!(
                src.is_some(),
                "ordinary window {expected:?} missing when allow_windows=true; collected={refract_sources:?} left={left_hwnd:?} right={right_hwnd:?}"
            );
            assert_eq!(src.unwrap().policy, desktop_lens::SourcePolicy::Refract);
        }

        glass.sync_live_lens(true, &[], None);
        let handles = glass.live_lens.as_ref().map_or(0, |l| l.handle_count());
        assert!(handles > 0 && handles <= desktop_lens::MAX_TOTAL_THUMBNAILS);

        let pump = || unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        };
        for _ in 0..8 {
            pump();
            glass.flush();
            std::thread::sleep(std::time::Duration::from_millis(35));
        }

        let mut gr = RECT::default();
        unsafe {
            let _ = GetWindowRect(glass.hwnd(), &mut gr);
        }
        let cw = (gr.right - gr.left).max(1) as u32;
        let ch = (gr.bottom - gr.top).max(1) as u32;
        let px_at = |px: u32, py: u32| -> (u8, u8, u8) {
            let mut bits = ptr::null_mut();
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: cw as i32,
                    biHeight: -(ch as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let screen = unsafe { GetDC(None) };
            let dc = unsafe { CreateCompatibleDC(Some(screen)) };
            let dib = unsafe {
                CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).expect("dib")
            };
            let old = unsafe { SelectObject(dc, HGDIOBJ(dib.0)) };
            let _ = unsafe {
                BitBlt(
                    dc,
                    0,
                    0,
                    cw as i32,
                    ch as i32,
                    Some(screen),
                    gr.left,
                    gr.top,
                    SRCCOPY,
                )
            };
            let rgb = if !bits.is_null() {
                let slice = unsafe {
                    std::slice::from_raw_parts(bits as *const u8, (cw * ch * 4) as usize)
                };
                let i = ((py.min(ch - 1) * cw + px.min(cw - 1)) * 4) as usize;
                (slice[i + 2], slice[i + 1], slice[i])
            } else {
                (0, 0, 0)
            };
            unsafe {
                let _ = SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
                let _ = DeleteDC(dc);
                let _ = ReleaseDC(None, screen);
            }
            rgb
        };
        let left_rim = px_at(cw / 4, 2);
        let right_rim = px_at(cw * 3 / 4, 2);
        println!(
            "multi-source probe: handles={handles} left_rim={left_rim:?} right_rim={right_rim:?}"
        );

        glass.sync_live_lens(false, &[], None);
        assert_eq!(
            glass.live_lens.as_ref().map_or(0, |l| l.handle_count()),
            0,
            "disabling window refraction should fall back to native glass for covering windows"
        );

        // Reproduce the 125% scale screenshot with the application ending
        // 18 pixels inside the top rim. A dark border should occur only once.
        let spec = GlassSpec {
            dpi_scale: 1.25,
            opacity: 0.2,
            ..spec
        };
        assert!(glass.update(spec));
        unsafe {
            SetWindowPos(
                left_hwnd,
                None,
                x,
                spec.y + 18 - h,
                half_w,
                h,
                SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            )
            .unwrap();
        }
        glass.sync_live_lens(true, &[], None);
        for _ in 0..6 {
            pump();
            glass.flush();
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let border: Vec<_> = (1..18).map(|y| px_at(100, y).2).collect();
        let text: Vec<_> = (1..18).map(|y| px_at(170, y).2).collect();
        println!("window ending 18px into rim: border={border:?}, mark={text:?}");

        unsafe {
            drop(glass);
            let _ = DestroyWindow(left_hwnd);
            let _ = DestroyWindow(right_hwnd);
            pump();
            let _ = DwmFlush();
            let _ = SetThreadDpiAwarenessContext(previous_dpi);
        }
        assert!(
            left_rim.2 > left_rim.0 + 100,
            "left rim should refract blue window: {left_rim:?}"
        );
        assert!(
            right_rim.0 > right_rim.2 + 100,
            "right rim should refract red window: {right_rim:?}"
        );
        assert!(
            border[..15].iter().all(|&v| v > 160),
            "duplicated border: {border:?}"
        );
        assert!(border[16] < 100, "lost window border: {border:?}");
        assert!(
            text[..8].iter().any(|&v| v < 135),
            "interior mark should bend: {text:?}"
        );
        assert!(
            text[8..12].iter().all(|&v| v > 190),
            "ghost of unbent mark: {text:?}"
        );
    }

    #[test]
    #[ignore = "live probe for maximized WS_OVERLAPPEDWINDOW behind Topmost glass"]
    fn probe_live_maximized_window_sources() {
        let _desktop = crate::window::desktop_test_guard();
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_TOPMOST, SW_MAXIMIZE, SWP_SHOWWINDOW, WS_OVERLAPPEDWINDOW,
        };
        let previous_dpi =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let cls_name = "GlideDock.MaxProbeWin";
        unsafe extern "system" fn def_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        let inst = register_class(cls_name, Some(def_proc)).expect("class");
        let cls = wide(cls_name);
        let title = wide("MaxProbe");
        let max_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                PCWSTR::from_raw(cls.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                600,
                400,
                None,
                None,
                Some(inst),
                None,
            )
            .expect("max hwnd")
        };
        let spec = GlassSpec {
            x: 600,
            y: 900,
            width: 800,
            height: 95,
            radius: 40.0,
            style: BackgroundStyle::LiquidGlass,
            dark: true,
            opacity: 0.20,
            dpi_scale: 1.25,
            clip_bottom_px: None,
        };
        let mut glass = GlassBackdrop::create_hidden(spec).expect("glass");
        unsafe {
            let _ = ShowWindow(max_hwnd, SW_MAXIMIZE);
            let _ = SetWindowPos(
                glass.hwnd(),
                Some(HWND_TOPMOST),
                spec.x,
                spec.y,
                spec.width as i32,
                spec.height as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let win_rect = crate::system::window_rect(max_hwnd);
        let ext_rect = crate::system::extended_frame_bounds(max_hwnd);
        let cloaked = crate::system::is_window_cloaked(max_hwnd);
        let s_off = collect_backdrop_sources(glass.hwnd(), spec, false, &[]);
        let s_on = collect_backdrop_sources(glass.hwnd(), spec, true, &[]);
        glass.sync_live_lens(false, &[], None);
        let h_off = glass.live_lens.as_ref().map_or(0, |l| l.handle_count());
        glass.sync_live_lens(true, &[], None);
        let h_on = glass.live_lens.as_ref().map_or(0, |l| l.handle_count());
        println!(
            "max_hwnd={max_hwnd:?} win_rect={win_rect:?} ext_rect={ext_rect:?} cloaked={cloaked}"
        );
        println!("sources(off)={s_off:?} handles={h_off}");
        println!("sources(on)={s_on:?} handles={h_on}");
        unsafe {
            drop(glass);
            let _ = DestroyWindow(max_hwnd);
            let _ = SetThreadDpiAwarenessContext(previous_dpi);
        }
        assert_eq!(s_off.len(), 1);
        assert_eq!(s_off[0].hwnd, max_hwnd);
        assert_eq!(s_off[0].policy, desktop_lens::SourcePolicy::Fallback);
        assert!(!s_off[0].is_desktop);
        assert_eq!(h_off, 0);
        assert_eq!(s_on.len(), 1);
        assert_eq!(s_on[0].hwnd, max_hwnd);
        assert_eq!(s_on[0].policy, desktop_lens::SourcePolicy::Refract);
        assert!(!s_on[0].is_desktop);
        assert!(h_on > 0 && h_on <= desktop_lens::MAX_TOTAL_THUMBNAILS);
    }
}
