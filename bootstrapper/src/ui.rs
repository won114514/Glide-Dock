//! Pure Win32 + Direct2D / DirectWrite frameless window matching the native
//! installer's compact `OperationStage`, with delta-time spring/cubic animations,
//! cached brushes, sliding source indicator, hover/press scale, and hand cursors.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::f32::consts::PI;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use dock_core::{LockRecover, ReleaseRouteMode};
use dock_platform_windows::release::ReleaseSource;
use dock_platform_windows::system::{animations_enabled, prefers_light_theme, windows_build};
use dock_platform_windows::window::apply_dwm_window_chrome;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE, D2D1CreateFactory,
    ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateRoundRectRgn, DeleteObject, EndPaint, HGDIOBJ, InvalidateRect, PAINTSTRUCT,
    ScreenToClient, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, HCURSOR, HTCAPTION, HTCLIENT, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW,
    LoadIconW, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SPI_GETWORKAREA, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetTimer, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};
use windows::core::{PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::downloader::{
    BootstrapConfig, PreparedRelease, WorkerEvent, browser_release_url, download_prepared,
    format_bytes, launch_verified_cache, prepare_release,
};

const WM_MOUSELEAVE: u32 = 0x02A3;

const WINDOW_W_DIP: f32 = 640.0;
const WINDOW_H_DIP: f32 = 480.0;
const TITLEBAR_H_DIP: f32 = 40.0;
const CLOSE_W_DIP: f32 = 40.0;
const CLOSE_H_DIP: f32 = 32.0;
const FOOTER_H_DIP: f32 = 64.0;
const QUIET_STRIP_H_DIP: f32 = 40.0;
const STAGE_W_DIP: f32 = 380.0;
const BAR_W_DIP: f32 = 280.0;
const BAR_H_DIP: f32 = 8.0;

const WM_APP_WORKER: u32 = WM_APP + 1;
const TIMER_REBUILD: usize = 3;
const TIMER_ANIM: usize = 1;
const TIMER_AUTOCLOSE: usize = 2;

const HIT_COUNT: usize = 8;

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn color(rgb: u32, alpha: f32) -> D2D1_COLOR_F {
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;
    D2D1_COLOR_F { r, g, b, a: alpha }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_color(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: lerp(a.r, b.r, t),
        g: lerp(a.g, b.g, t),
        b: lerp(a.b, b.b, t),
        a: lerp(a.a, b.a, t),
    }
}

/// Frame-rate-independent exponential smoothing factor (`lambda` ~ 12–28).
fn exp_smooth(current: f32, target: f32, dt: f32, lambda: f32) -> f32 {
    let diff = target - current;
    if diff.abs() < 0.001 {
        target
    } else {
        current + diff * (1.0 - (-lambda * dt).exp())
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    const C1: f32 = 1.701_58;
    const C3: f32 = C1 + 1.0;
    1.0 + C3 * (t - 1.0).powi(3) + C1 * (t - 1.0).powi(2)
}

fn pt(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

fn rrect(left: f32, top: f32, right: f32, bottom: f32, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: rect(left, top, right, bottom),
        radiusX: radius,
        radiusY: radius,
    }
}

fn scale_around(cx: f32, cy: f32, scale: f32) -> Matrix3x2 {
    Matrix3x2 {
        M11: scale,
        M12: 0.0,
        M21: 0.0,
        M22: scale,
        M31: cx * (1.0 - scale),
        M32: cy * (1.0 - scale),
    }
}

fn hit_contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

fn mode_index(mode: ReleaseRouteMode) -> f32 {
    match mode {
        ReleaseRouteMode::Smart => 0.0,
        ReleaseRouteMode::Cnb => 1.0,
        ReleaseRouteMode::Github => 2.0,
    }
}

fn source_pill_bounds(index: usize, top: f32, bottom: f32) -> D2D_RECT_F {
    let widths = [42.0_f32, 42.0, 56.0];
    let mut x = 22.0_f32;
    for w in widths.iter().take(index) {
        x += *w + 4.0;
    }
    rect(x, top, x + widths[index], bottom)
}

#[derive(Clone, Copy)]
struct Palette {
    dark: bool,
    canvas: D2D1_COLOR_F,
    subtle: D2D1_COLOR_F,
    hover: D2D1_COLOR_F,
    pressed: D2D1_COLOR_F,
    divider: D2D1_COLOR_F,
    hairline: D2D1_COLOR_F,
    hairline_hover: D2D1_COLOR_F,
    window_border: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    subtitle: D2D1_COLOR_F,
    muted: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    accent_bright: D2D1_COLOR_F,
    accent_hover: D2D1_COLOR_F,
    accent_pressed: D2D1_COLOR_F,
    accent_fg: D2D1_COLOR_F,
    track: D2D1_COLOR_F,
    error: D2D1_COLOR_F,
    close_hover: D2D1_COLOR_F,
    close_pressed: D2D1_COLOR_F,
}

impl Palette {
    fn from_dark(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                canvas: color(0x141414, 1.0),
                subtle: color(0x1b1b1b, 1.0),
                hover: color(0x262626, 1.0),
                pressed: color(0x1f1f1f, 1.0),
                divider: color(0x242424, 1.0),
                hairline: color(0x2a2a2a, 1.0),
                hairline_hover: color(0x404040, 1.0),
                window_border: color(0x343434, 1.0),
                text: color(0xf1f5f9, 1.0),
                subtitle: color(0x999999, 1.0),
                muted: color(0x8f8f8f, 1.0),
                accent: color(0x60cdff, 1.0),
                accent_bright: color(0x85daff, 1.0),
                accent_hover: color(0x75d4ff, 1.0),
                accent_pressed: color(0x4ab9eb, 1.0),
                accent_fg: color(0x0e141b, 1.0),
                track: color(0x282828, 1.0),
                error: color(0xff9999, 1.0),
                close_hover: color(0xc42b1c, 1.0),
                close_pressed: color(0xa52418, 1.0),
            }
        } else {
            Self {
                dark,
                canvas: color(0xffffff, 1.0),
                subtle: color(0xf7f7f7, 1.0),
                hover: color(0xeeeeee, 1.0),
                pressed: color(0xe4e4e4, 1.0),
                divider: color(0xececec, 1.0),
                hairline: color(0xe8e8e8, 1.0),
                hairline_hover: color(0xcfcfcf, 1.0),
                window_border: color(0xd8d8d8, 1.0),
                text: color(0x0f172a, 1.0),
                subtitle: color(0x6e6e6e, 1.0),
                muted: color(0x6e6e6e, 1.0),
                accent: color(0x0067c0, 1.0),
                accent_bright: color(0x1f7fd2, 1.0),
                accent_hover: color(0x005aa8, 1.0),
                accent_pressed: color(0x004c8f, 1.0),
                accent_fg: color(0xffffff, 1.0),
                track: color(0xebebeb, 1.0),
                error: color(0xbc2431, 1.0),
                close_hover: color(0xc42b1c, 1.0),
                close_pressed: color(0xa52418, 1.0),
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitId {
    Close,
    SourceSmart,
    SourceCnb,
    SourceGithub,
    CancelLink,
    Primary,
    Secondary,
    FooterLink,
}

impl HitId {
    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy)]
struct ButtonRect {
    id: HitId,
    bounds: D2D_RECT_F,
}

#[derive(Clone)]
enum Phase {
    Checking,
    Ready {
        cached: bool,
        has_partial: bool,
    },
    Downloading {
        source: ReleaseSource,
        received: u64,
        total: u64,
        bytes_per_sec: u64,
        resumed: bool,
    },
    Verifying,
    Launching {
        cached: bool,
    },
    Launched,
    Cancelled {
        has_partial: bool,
    },
    Failed {
        title: String,
        detail: String,
        failed_source: Option<ReleaseSource>,
        has_partial: bool,
    },
}

struct Brushes {
    canvas: ID2D1SolidColorBrush,
    subtle: ID2D1SolidColorBrush,
    divider: ID2D1SolidColorBrush,
    window_border: ID2D1SolidColorBrush,
    text: ID2D1SolidColorBrush,
    subtitle: ID2D1SolidColorBrush,
    accent: ID2D1SolidColorBrush,
    accent_fg: ID2D1SolidColorBrush,
    track: ID2D1SolidColorBrush,
    error: ID2D1SolidColorBrush,
    white: ID2D1SolidColorBrush,
    dynamic: ID2D1SolidColorBrush,
}

impl Brushes {
    fn new(target: &ID2D1HwndRenderTarget, pal: Palette) -> windows::core::Result<Self> {
        let mk = |c: D2D1_COLOR_F| unsafe { target.CreateSolidColorBrush(&c, None) };
        Ok(Self {
            canvas: mk(pal.canvas)?,
            subtle: mk(pal.subtle)?,
            divider: mk(pal.divider)?,
            window_border: mk(pal.window_border)?,
            text: mk(pal.text)?,
            subtitle: mk(pal.subtitle)?,
            accent: mk(pal.accent)?,
            accent_fg: mk(pal.accent_fg)?,
            track: mk(pal.track)?,
            error: mk(pal.error)?,
            white: mk(color(0xffffff, 1.0))?,
            dynamic: mk(pal.accent)?,
        })
    }

    fn set_dynamic(&self, c: D2D1_COLOR_F) -> &ID2D1SolidColorBrush {
        unsafe {
            self.dynamic.SetColor(&c);
        }
        &self.dynamic
    }
}

struct Gfx {
    d2d: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    brushes: Option<Brushes>,
    logo: ID2D1PathGeometry,
    stroke_round: ID2D1StrokeStyle,
    fmt_caption: IDWriteTextFormat,
    fmt_title: IDWriteTextFormat,
    fmt_subtitle: IDWriteTextFormat,
    fmt_error_body: IDWriteTextFormat,
    fmt_percent: IDWriteTextFormat,
    fmt_link: IDWriteTextFormat,
    fmt_link_center: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,
    cursor_arrow: HCURSOR,
    cursor_hand: HCURSOR,
}

impl Gfx {
    fn new() -> windows::core::Result<Self> {
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let logo = build_brand_geometry(&d2d)?;
        let stroke_round = unsafe {
            d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    ..Default::default()
                },
                None,
            )?
        };
        let font = w!("Microsoft YaHei UI");
        let locale = w!("zh-CN");
        let make_fmt = |size: f32, weight, align, wrap| unsafe {
            let fmt = dwrite.CreateTextFormat(
                font,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                locale,
            )?;
            fmt.SetTextAlignment(align)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(wrap)?;
            Ok::<_, windows::core::Error>(fmt)
        };
        let fmt_caption = make_fmt(
            13.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let fmt_title = make_fmt(
            24.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let fmt_subtitle = make_fmt(
            12.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let fmt_error_body = make_fmt(
            13.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_WRAP,
        )?;
        let fmt_percent = make_fmt(
            15.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let fmt_link = make_fmt(
            12.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let fmt_link_center = make_fmt(
            12.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let fmt_btn = make_fmt(
            13.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        Ok(Self {
            d2d,
            target: None,
            brushes: None,
            logo,
            stroke_round,
            fmt_caption,
            fmt_title,
            fmt_subtitle,
            fmt_error_body,
            fmt_percent,
            fmt_link,
            fmt_link_center,
            fmt_btn,
            cursor_arrow: unsafe { LoadCursorW(None, IDC_ARROW)? },
            cursor_hand: unsafe { LoadCursorW(None, IDC_HAND)? },
        })
    }

    fn invalidate_brushes(&mut self) {
        self.brushes = None;
    }

    fn ensure_resources(
        &mut self,
        hwnd: HWND,
        dpi: f32,
        pal: Palette,
    ) -> windows::core::Result<()> {
        if self.target.is_none() {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let w = (rc.right - rc.left).max(1) as u32;
            let h = (rc.bottom - rc.top).max(1) as u32;
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let target = unsafe { self.d2d.CreateHwndRenderTarget(&rt_props, &hwnd_props)? };
            unsafe {
                target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            }
            self.brushes = None;
            self.target = Some(target);
        }
        if self.brushes.is_none()
            && let Some(target) = &self.target
        {
            self.brushes = Some(Brushes::new(target, pal)?);
        }
        Ok(())
    }
}

/// Exact Glide-Dock skewed G mark (matches `installer/operation-stage.slint`, 128x128 viewbox).
fn build_brand_geometry(d2d: &ID2D1Factory) -> windows::core::Result<ID2D1PathGeometry> {
    let geo = unsafe { d2d.CreatePathGeometry()? };
    let sink = unsafe { geo.Open()? };
    unsafe {
        sink.BeginFigure(pt(111.0478, 35.0), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(pt(94.6814, 48.0));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(88.7324, 38.0),
            point2: pt(81.1529, 34.0),
            point3: pt(68.1529, 34.0),
        });
        sink.AddLine(pt(63.1529, 34.0));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(46.1529, 34.0),
            point2: pt(36.1018, 44.0),
            point3: pt(34.315, 61.0),
        });
        sink.AddLine(pt(33.6844, 67.0));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(31.8976, 84.0),
            point2: pt(39.8466, 94.0),
            point3: pt(56.8466, 94.0),
        });
        sink.AddLine(pt(64.8466, 94.0));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(78.8466, 94.0),
            point2: pt(88.5823, 87.0),
            point3: pt(92.8436, 75.0),
        });
        sink.AddLine(pt(57.8436, 75.0));
        sink.AddLine(pt(70.8406, 56.0));
        sink.AddLine(pt(114.8406, 56.0));
        sink.AddLine(pt(113.6844, 67.0));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(110.6364, 96.0),
            point2: pt(90.7445, 114.0),
            point3: pt(61.7445, 114.0),
        });
        sink.AddLine(pt(55.7445, 114.0));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(26.7445, 114.0),
            point2: pt(10.6364, 96.0),
            point3: pt(13.6844, 67.0),
        });
        sink.AddLine(pt(14.315, 61.0));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(17.3631, 32.0),
            point2: pt(37.2549, 14.0),
            point3: pt(66.2549, 14.0),
        });
        sink.AddLine(pt(70.2549, 14.0));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: pt(91.2549, 14.0),
            point2: pt(104.4141, 22.0),
            point3: pt(111.0478, 35.0),
        });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
    }
    Ok(geo)
}

/// Smooth interpolated animation values (all updated with frame-rate-independent `dt`).
struct Anim {
    hover: [f32; HIT_COUNT],
    press: [f32; HIT_COUNT],
    source_pos: f32,
    footer_t: f32,
    strip_t: f32,
    bar_t: f32,
    panel_h: f32,
    display_progress: f32,
    phase_change_at: Instant,
    done_at: Option<Instant>,
    last_title: String,
    last_frame: Instant,
}

impl Anim {
    fn new(mode: ReleaseRouteMode) -> Self {
        let now = Instant::now();
        Self {
            hover: [0.0; HIT_COUNT],
            press: [0.0; HIT_COUNT],
            source_pos: mode_index(mode),
            footer_t: 0.0,
            strip_t: 1.0,
            bar_t: 1.0,
            panel_h: 84.0,
            display_progress: 0.0,
            phase_change_at: now,
            done_at: None,
            last_title: String::new(),
            last_frame: now,
        }
    }
}

type EventQueue = Arc<Mutex<VecDeque<(u64, WorkerEvent)>>>;

struct AppState {
    hwnd: HWND,
    config: BootstrapConfig,
    mode: ReleaseRouteMode,
    tag: Option<String>,
    prepared: Option<PreparedRelease>,
    phase: Phase,
    palette: Palette,
    motion: bool,
    low_integrity: bool,
    dpi: f32,
    anim_start: Instant,
    anim: Anim,
    hovered: Option<HitId>,
    pressed: Option<HitId>,
    tracking_leave: bool,
    timer_running: bool,
    minimized: bool,
    draw_failures: u8,
    buttons: Vec<ButtonRect>,
    queue: EventQueue,
    worker_gen: u64,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    closing: bool,
    gfx: Gfx,
}

thread_local! {
    static APP_CELL: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut AppState) -> R) -> Option<R> {
    APP_CELL.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

mod animation;
mod drawing;
mod layout;
mod tasks;
impl AppState {
    fn is_ready(&self) -> bool {
        matches!(self.phase, Phase::Ready { .. })
    }

    fn is_error_or_cancelled(&self) -> bool {
        matches!(self.phase, Phase::Cancelled { .. } | Phase::Failed { .. })
    }

    fn shows_footer(&self) -> bool {
        self.is_ready() || self.is_error_or_cancelled()
    }

    fn shows_strip(&self) -> bool {
        matches!(self.phase, Phase::Checking | Phase::Downloading { .. })
    }

    fn is_done_visual(&self) -> bool {
        matches!(self.phase, Phase::Launching { .. } | Phase::Launched)
    }

    fn is_running_progress(&self) -> bool {
        matches!(
            self.phase,
            Phase::Checking | Phase::Downloading { .. } | Phase::Verifying
        )
    }

    fn target_panel_h(&self) -> f32 {
        if self.is_done_visual() {
            0.0
        } else if self.is_ready() {
            38.0
        } else {
            84.0
        }
    }

    fn target_progress(&self) -> f32 {
        match self.phase {
            Phase::Downloading {
                received, total, ..
            } if total > 0 => (received as f32 / total as f32).clamp(0.0, 1.0),
            Phase::Verifying | Phase::Launching { .. } | Phase::Launched => 1.0,
            _ => 0.0,
        }
    }

    fn mark_phase_transition(&mut self, title: &str) {
        if self.anim.last_title != title {
            self.anim.last_title = title.to_string();
            self.anim.phase_change_at = Instant::now();
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn apply_chrome(&self) {
        let dark = self.palette.dark;
        apply_dwm_window_chrome(self.hwnd, true, dark, false);
        if windows_build() >= 22000 {
            let border_color: u32 = if dark { 0x0034_3434 } else { 0x00D8_D8D8 };
            unsafe {
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWINDOWATTRIBUTE(34),
                    std::ptr::from_ref(&border_color).cast(),
                    std::mem::size_of_val(&border_color) as u32,
                );
            }
        } else {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(self.hwnd, &mut rc);
                let radius = ((8.0 * self.dpi / 96.0).round() as i32).max(1) * 2;
                let rgn = CreateRoundRectRgn(0, 0, rc.right + 1, rc.bottom + 1, radius, radius);
                if !rgn.is_invalid() && SetWindowRgn(self.hwnd, Some(rgn), true) == 0 {
                    let _ = DeleteObject(HGDIOBJ(rgn.0));
                }
            }
        }
    }

    fn next_worker_slot(&mut self) -> (u64, Arc<AtomicBool>, EventQueue, isize) {
        self.stop_worker_nonblocking();
        self.worker_gen = self.worker_gen.wrapping_add(1);
        let generation = self.worker_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        (generation, cancel, self.queue.clone(), self.hwnd.0 as isize)
    }

    fn describe_state(&self) -> (String, String, String, f32, bool) {
        let tag_label = self.tag.as_deref().unwrap_or("");
        match &self.phase {
            Phase::Checking => (
                "安装 Glide-Dock".into(),
                "正在检查最新版本".into(),
                String::new(),
                0.0,
                true,
            ),
            Phase::Ready {
                cached,
                has_partial,
            } => {
                let size_text = self
                    .prepared
                    .as_ref()
                    .filter(|p| p.installer_size > 0)
                    .map(|p| format!(" · {}", format_bytes(p.installer_size)))
                    .unwrap_or_default();
                let source_text = self
                    .prepared
                    .as_ref()
                    .map(|p| format!(" · {}", p.primary_source.label()))
                    .unwrap_or_default();
                let subtitle = if *cached {
                    format!("{tag_label}{size_text} · 已找到校验通过的本地安装包")
                } else if *has_partial {
                    format!("{tag_label}{size_text}{source_text} · 检测到下载断点")
                } else {
                    format!("{tag_label}{size_text}{source_text}")
                };
                (
                    "安装 Glide-Dock".into(),
                    subtitle,
                    String::new(),
                    0.0,
                    false,
                )
            }
            Phase::Downloading {
                source,
                received,
                total,
                bytes_per_sec,
                resumed,
            } => {
                let speed = if *bytes_per_sec > 0 {
                    format!(" · {}/s", format_bytes(*bytes_per_sec))
                } else {
                    String::new()
                };
                let size_text = if *total > 0 {
                    format!("{} / {}", format_bytes(*received), format_bytes(*total))
                } else {
                    format_bytes(*received)
                };
                let resume_tag = if *resumed { " · 续传" } else { "" };
                let pct = if *total > 0 {
                    format!(
                        "{}%",
                        ((*received as f64 / *total as f64) * 100.0).min(100.0) as u32
                    )
                } else {
                    String::new()
                };
                (
                    "下载 Glide-Dock".into(),
                    format!("{} · {size_text}{speed}{resume_tag}", source.label()),
                    pct,
                    self.anim.display_progress,
                    *total == 0,
                )
            }
            Phase::Verifying => (
                "校验 Glide-Dock".into(),
                "核对安装包完整性".into(),
                String::new(),
                1.0,
                true,
            ),
            Phase::Launching { cached } => (
                "已准备就绪".into(),
                if *cached {
                    "正在启动已校验的安装向导".into()
                } else {
                    "正在启动安装向导".into()
                },
                String::new(),
                1.0,
                false,
            ),
            Phase::Launched => (
                "已准备就绪".into(),
                String::new(),
                String::new(),
                1.0,
                false,
            ),
            Phase::Cancelled { has_partial } => (
                "已取消下载".into(),
                if *has_partial {
                    "已保留下载进度，下次可继续下载。".into()
                } else {
                    "随时可重新开始下载。".into()
                },
                String::new(),
                0.0,
                false,
            ),
            Phase::Failed { title, detail, .. } => {
                (title.clone(), detail.clone(), String::new(), 0.0, false)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_source_tabs(
    target: &ID2D1HwndRenderTarget,
    br: &Brushes,
    fmt: &IDWriteTextFormat,
    buttons: &[ButtonRect],
    source_pos: f32,
    hover: &[f32; HIT_COUNT],
    pal: Palette,
    alpha: f32,
    slide_y: f32,
) {
    let tab_ids = [
        (HitId::SourceSmart, "智能"),
        (HitId::SourceCnb, "CNB"),
        (HitId::SourceGithub, "GitHub"),
    ];
    let Some(first_btn) = buttons.iter().find(|b| b.id == HitId::SourceSmart) else {
        return;
    };
    let top = first_btn.bounds.top + slide_y;
    let bottom = first_btn.bounds.bottom + slide_y;

    // Sliding soft-accent pill behind the active mirror tab
    let clamped = source_pos.clamp(0.0, 2.0);
    let idx0 = clamped.floor() as usize;
    let idx1 = (idx0 + 1).min(2);
    let frac = clamped - idx0 as f32;
    let r0 = source_pill_bounds(idx0, top, bottom);
    let r1 = source_pill_bounds(idx1, top, bottom);
    let pill = rrect(
        lerp(r0.left, r1.left, frac),
        top,
        lerp(r0.right, r1.right, frac),
        bottom,
        6.0,
    );
    let pill_bg = D2D1_COLOR_F {
        a: alpha * if pal.dark { 0.16 } else { 0.09 },
        ..pal.accent
    };
    unsafe {
        target.FillRoundedRectangle(&pill, br.set_dynamic(pill_bg));
    }

    for (i, (id, label)) in tab_ids.into_iter().enumerate() {
        let Some(btn) = buttons.iter().find(|b| b.id == id) else {
            continue;
        };
        let active_t = (1.0 - (source_pos - i as f32).abs()).clamp(0.0, 1.0);
        let hov = hover[id.index()];
        let tr = rect(
            btn.bounds.left,
            btn.bounds.top + slide_y,
            btn.bounds.right,
            btn.bounds.bottom + slide_y,
        );
        if hov > 0.01 && active_t < 0.8 {
            let hbg = D2D1_COLOR_F {
                a: alpha * hov * (1.0 - active_t) * 0.55,
                ..pal.hover
            };
            unsafe {
                target.FillRoundedRectangle(
                    &rrect(tr.left, tr.top, tr.right, tr.bottom, 6.0),
                    br.set_dynamic(hbg),
                );
            }
        }
        let col = D2D1_COLOR_F {
            a: alpha * (0.72 + 0.28 * active_t.max(hov)),
            ..lerp_color(lerp_color(pal.muted, pal.text, hov), pal.accent, active_t)
        };
        let s = wide(label);
        unsafe {
            target.DrawText(
                &s[..s.len() - 1],
                fmt,
                &tr,
                br.set_dynamic(col),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn push_event(queue: &EventQueue, hwnd_raw: isize, generation: u64, event: WorkerEvent) {
    queue.lock_recover().push_back((generation, event));
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd_raw as *mut _)),
            WM_APP_WORKER,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

fn px_to_dip(px: i32, dpi: f32) -> f32 {
    px as f32 * 96.0 / dpi.max(96.0)
}

fn point_from_lparam(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xffff) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            with_state(|state| {
                state.paint();
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_APP_WORKER => {
            with_state(|state| state.drain_events());
            LRESULT(0)
        }
        WM_TIMER => {
            let id = wparam.0;
            if id == TIMER_AUTOCLOSE {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_AUTOCLOSE);
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            if id == TIMER_REBUILD {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_REBUILD);
                }
                with_state(|state| {
                    if !state.minimized {
                        state.invalidate();
                    }
                });
            }
            if id == TIMER_ANIM {
                with_state(|state| state.invalidate());
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xffff) == HTCLIENT as isize {
                let handled = with_state(|state| {
                    let cursor = if matches!(state.hovered, Some(id) if id != HitId::Close) {
                        state.gfx.cursor_hand
                    } else {
                        state.gfx.cursor_arrow
                    };
                    unsafe {
                        SetCursor(Some(cursor));
                    }
                    true
                })
                .unwrap_or(false);
                if handled {
                    return LRESULT(1);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SETTINGCHANGE => {
            with_state(|state| {
                state.palette = Palette::from_dark(!prefers_light_theme());
                state.motion = animations_enabled();
                state.gfx.invalidate_brushes();
                state.apply_chrome();
                state.ensure_animating();
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xffff) as f32;
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            with_state(|state| {
                state.dpi = new_dpi;
                if let Some(target) = &state.gfx.target {
                    unsafe {
                        target.SetDpi(new_dpi, new_dpi);
                    }
                }
                state.apply_chrome();
                state.invalidate();
            });
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xffff) as u32;
            let h = ((lparam.0 >> 16) & 0xffff) as u32;
            with_state(|state| {
                state.minimized = w == 0
                    || h == 0
                    || wparam.0 == windows::Win32::UI::WindowsAndMessaging::SIZE_MINIMIZED as usize;
                if state.minimized {
                    state.stop_timer_if_idle(false);
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_REBUILD);
                    }
                    return;
                }
                if state.gfx.target.as_ref().is_some_and(|target| unsafe {
                    target
                        .Resize(&D2D_SIZE_U {
                            width: w,
                            height: h,
                        })
                        .is_err()
                }) {
                    state.discard_target();
                }
                state.draw_failures = 0;
                state.ensure_animating();
            });
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let (sx, sy) = point_from_lparam(lparam);
            let mut client = POINT { x: sx, y: sy };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut client);
            }
            let hit = with_state(|state| {
                let x = px_to_dip(client.x, state.dpi);
                let y = px_to_dip(client.y, state.dpi);
                if (0.0..TITLEBAR_H_DIP).contains(&y) && (0.0..WINDOW_W_DIP - 50.0).contains(&x) {
                    HTCAPTION as isize
                } else {
                    HTCLIENT as isize
                }
            })
            .unwrap_or(HTCLIENT as isize);
            LRESULT(hit)
        }
        WM_MOUSEMOVE => {
            let (px, py) = point_from_lparam(lparam);
            with_state(|state| {
                if !state.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    state.tracking_leave = true;
                }
                let x = px_to_dip(px, state.dpi);
                let y = px_to_dip(py, state.dpi);
                let next = state.hit_test(x, y);
                if next != state.hovered {
                    state.hovered = next;
                    state.ensure_animating();
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_state(|state| {
                state.tracking_leave = false;
                if state.hovered.is_some() || state.pressed.is_some() {
                    state.hovered = None;
                    state.pressed = None;
                    state.ensure_animating();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (px, py) = point_from_lparam(lparam);
            with_state(|state| {
                let x = px_to_dip(px, state.dpi);
                let y = px_to_dip(py, state.dpi);
                let hit = state.hit_test(x, y);
                if hit.is_some() {
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
                state.pressed = hit;
                state.ensure_animating();
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (px, py) = point_from_lparam(lparam);
            unsafe {
                let _ = ReleaseCapture();
            }
            with_state(|state| {
                let x = px_to_dip(px, state.dpi);
                let y = px_to_dip(py, state.dpi);
                let hit = state.hit_test(x, y);
                let fired = hit.filter(|id| state.pressed == Some(*id));
                state.pressed = None;
                if let Some(id) = fired {
                    state.handle_button(id);
                }
                state.ensure_animating();
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                with_state(|state| state.request_close());
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                with_state(|state| {
                    if state.shows_footer() {
                        state.handle_button(HitId::Primary);
                    }
                });
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            with_state(|state| state.request_close());
            LRESULT(0)
        }
        WM_DESTROY => {
            with_state(|state| {
                state.cancel.store(true, Ordering::Relaxed);
                let _ = state.worker.take();
            });
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Opens the bootstrapper window and drives the event loop until exit.
pub fn run(config: BootstrapConfig, low_integrity: bool) -> windows::core::Result<()> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("GlideDockBootstrapperWindow");
    // `winres` embeds the application icon as integer resource ID 1 (`MAKEINTRESOURCEW(1)`).
    let icon = unsafe {
        LoadIconW(
            Some(instance.into()),
            PCWSTR(std::ptr::without_provenance(1)),
        )
        .ok()
    };
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        hIcon: icon.unwrap_or_default(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let style: WINDOW_STYLE = WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX;
    let ex_style: WINDOW_EX_STYLE = WINDOW_EX_STYLE(0);
    let title = w!("Glide-Dock 安装程序");
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name,
            title,
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WINDOW_W_DIP as i32,
            WINDOW_H_DIP as i32,
            None,
            None,
            Some(instance.into()),
            None,
        )?
    };

    let dpi = unsafe { GetDpiForWindow(hwnd).max(96) as f32 };
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: (WINDOW_W_DIP * dpi / 96.0).round() as i32,
        bottom: (WINDOW_H_DIP * dpi / 96.0).round() as i32,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, ex_style, dpi as u32);
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let mut work = RECT::default();
    let (cx, cy) = unsafe {
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            Default::default(),
        )
        .is_ok()
        {
            (
                work.left + ((work.right - work.left) - w) / 2,
                work.top + ((work.bottom - work.top) - h) / 2,
            )
        } else {
            (CW_USEDEFAULT, CW_USEDEFAULT)
        }
    };
    unsafe {
        let _ = SetWindowPos(hwnd, None, cx, cy, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }

    let mode = config.route_mode;
    let state = AppState {
        hwnd,
        config,
        mode,
        tag: None,
        prepared: None,
        phase: Phase::Checking,
        palette: Palette::from_dark(!prefers_light_theme()),
        motion: animations_enabled(),
        low_integrity,
        dpi,
        anim_start: Instant::now(),
        anim: Anim::new(mode),
        hovered: None,
        pressed: None,
        tracking_leave: false,
        timer_running: false,
        minimized: false,
        draw_failures: 0,
        buttons: Vec::new(),
        queue: Arc::new(Mutex::new(VecDeque::new())),
        worker_gen: 0,
        cancel: Arc::new(AtomicBool::new(false)),
        worker: None,
        closing: false,
        gfx: Gfx::new()?,
    };
    APP_CELL.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    with_state(|s| {
        s.apply_chrome();
        s.start_prepare(mode);
    });
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
