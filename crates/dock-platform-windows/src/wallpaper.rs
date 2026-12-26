//! Per-monitor desktop wallpaper sampling and dynamic-wallpaper detection.
//!
//! Used by Liquid Glass on `DockLayer::Desktop` to obtain an exact static
//! wallpaper patch behind the dock capsule for true SDF Snell refraction with
//! zero continuous screen capture and 0% idle CPU/GPU.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::UNIX_EPOCH;

use windows::Win32::Foundation::{GENERIC_READ, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICFormatConverter, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance, CoTaskMemFree,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ};
use windows::Win32::UI::Shell::{
    DESKTOP_WALLPAPER_POSITION, DWPOS_CENTER, DWPOS_FILL, DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH,
    DWPOS_TILE, DesktopWallpaper, IDesktopWallpaper,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, FindWindowW, GetClassNameW, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SPI_GETDESKWALLPAPER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW, WM_APP,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use dock_core::LockRecover;

use crate::com::ComGuard;
use crate::monitor::WorkArea;
use crate::registry::Key as RegistryKey;
use crate::window::wide;

/// Posted to the dock window when a wallpaper sampling request completes.
pub const WM_APP_WALLPAPER_READY: u32 = WM_APP + 17;

/// Maximum pixel count allowed when decoding a tiled wallpaper in full.
const MAX_TILE_IMAGE_PIXELS: u64 = 64_000_000;

/// Maximum byte size allowed for a single `CopyPixels` band (64 MiB RGBA).
const MAX_BAND_BYTES: usize = 64 * 1024 * 1024;

/// Desktop wallpaper placement mode matching `DESKTOP_WALLPAPER_POSITION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperPosition {
    /// Centered at native pixel dimensions; background color fills margins.
    Center,
    /// Repeated from the monitor's top-left corner.
    Tile,
    /// Non-uniformly stretched to fill the monitor rectangle.
    Stretch,
    /// Uniformly scaled to fit inside the monitor rectangle; margins show background color.
    Fit,
    /// Uniformly scaled and center-cropped to cover the monitor rectangle.
    Fill,
    /// Uniformly scaled and center-cropped to cover the union of all monitors.
    Span,
}

impl From<DESKTOP_WALLPAPER_POSITION> for WallpaperPosition {
    fn from(value: DESKTOP_WALLPAPER_POSITION) -> Self {
        match value {
            DWPOS_CENTER => Self::Center,
            DWPOS_TILE => Self::Tile,
            DWPOS_STRETCH => Self::Stretch,
            DWPOS_FIT => Self::Fit,
            DWPOS_SPAN => Self::Span,
            DWPOS_FILL => Self::Fill,
            _ => Self::Fill,
        }
    }
}

/// Request submitted to [`WallpaperService`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WallpaperRequest {
    /// Monotonic caller generation to discard stale responses.
    pub generation: u64,
    /// Full physical monitor rectangle (including taskbar).
    pub monitor_screen: WorkArea,
    /// Dock capsule screen rectangle `(x, y, width, height)`.
    pub dock_rect: (i32, i32, u32, u32),
    /// Extra border pixels around `dock_rect` for refraction/blur sampling.
    pub pad_px: u32,
    /// Forces re-querying shell wallpaper metadata even when geometry matches.
    pub force_refresh: bool,
    /// Whether the caller currently holds a valid wallpaper strip matching `dock_rect`.
    pub has_current_strip: bool,
}

/// Outcome returned asynchronously by [`WallpaperService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WallpaperResult {
    /// Exact cropped opaque RGBA wallpaper patch covering `dock_rect` plus padding.
    Ready {
        /// Echoed request generation.
        generation: u64,
        /// Echoed capsule rectangle `(x, y, width, height)`.
        dock_rect: (i32, i32, u32, u32),
        /// Virtual-screen origin `(x, y)` of the returned patch.
        crop_origin: (i32, i32),
        /// Patch width in pixels.
        width: u32,
        /// Patch height in pixels.
        height: u32,
        /// Top-down opaque RGBA pixels (`width * height * 4`).
        rgba: Vec<u8>,
    },
    /// A third-party animated/dynamic wallpaper host covers the target monitor.
    DynamicWallpaper {
        /// Echoed request generation.
        generation: u64,
    },
    /// Static wallpaper metadata or decoding was unavailable.
    Unavailable {
        /// Echoed request generation.
        generation: u64,
    },
}

/// Background STA worker that queries `IDesktopWallpaper` and decodes cropped
/// wallpaper patches via WIC without blocking the dock UI thread.
pub struct WallpaperService {
    wake: mpsc::SyncSender<()>,
    pending: Arc<Mutex<Option<WallpaperRequest>>>,
    ready: Arc<Mutex<Option<WallpaperResult>>>,
}

impl WallpaperService {
    /// Spawns the wallpaper worker thread targeting `hwnd` with [`WM_APP_WALLPAPER_READY`].
    #[must_use]
    pub fn spawn(hwnd: HWND) -> Self {
        let (wake, rx) = mpsc::sync_channel(1);
        let pending = Arc::new(Mutex::new(None));
        let ready = Arc::new(Mutex::new(None));
        let requests = Arc::clone(&pending);
        let results = Arc::clone(&ready);
        let hwnd_value = hwnd.0 as isize;
        let spawn_result = thread::Builder::new()
            .name("glide-dock-wallpaper".to_string())
            .spawn(move || {
                let _com = ComGuard::sta();
                let mut last_key: Option<WallpaperCacheKey> = None;
                while rx.recv().is_ok() {
                    let Some(request) = requests.lock_recover().take() else {
                        continue;
                    };
                    let result = process_request(request, &mut last_key);
                    let Some(result) = result else {
                        continue;
                    };
                    if results.lock_recover().replace(result).is_some() {
                        continue;
                    }
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_value as *mut _)),
                            WM_APP_WALLPAPER_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
        if let Err(error) = spawn_result {
            tracing::warn!(%error, "could not start wallpaper sampler worker");
        }
        Self {
            wake,
            pending,
            ready,
        }
    }

    /// Replace queued work and coalesce wakeups while WIC is decoding.
    pub fn request(&self, request: WallpaperRequest) {
        *self.pending.lock_recover() = Some(request);
        let _ = self.wake.try_send(());
    }

    /// Takes the newest completed crop.
    #[must_use]
    pub fn take_latest(&self) -> Option<WallpaperResult> {
        self.ready.lock_recover().take()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WallpaperDescriptor {
    path: Option<PathBuf>,
    modified_ns: u128,
    file_len: u64,
    position: WallpaperPosition,
    bg_rgb: [u8; 3],
    monitor_rect: WorkArea,
    span_rect: WorkArea,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WallpaperCacheKey {
    descriptor: WallpaperDescriptor,
    crop: WorkArea,
}

struct CoTaskMemPwstr(PWSTR);

impl CoTaskMemPwstr {
    fn to_string_lossy(&self) -> String {
        if self.0.is_null() {
            String::new()
        } else {
            unsafe { self.0.to_string() }.unwrap_or_default()
        }
    }
}

impl Drop for CoTaskMemPwstr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0.0.cast::<c_void>().cast_const())) };
        }
    }
}

fn process_request(
    request: WallpaperRequest,
    last_key: &mut Option<WallpaperCacheKey>,
) -> Option<WallpaperResult> {
    if has_dynamic_wallpaper_on(request.monitor_screen) {
        *last_key = None;
        return Some(WallpaperResult::DynamicWallpaper {
            generation: request.generation,
        });
    }

    let pad = request.pad_px as i32;
    let crop = WorkArea {
        left: request.dock_rect.0.saturating_sub(pad),
        top: request.dock_rect.1.saturating_sub(pad),
        right: request
            .dock_rect
            .0
            .saturating_add(request.dock_rect.2.max(1) as i32)
            .saturating_add(pad),
        bottom: request
            .dock_rect
            .1
            .saturating_add(request.dock_rect.3.max(1) as i32)
            .saturating_add(pad),
    };
    let crop_w = crop.width().max(1) as u32;
    let crop_h = crop.height().max(1) as u32;

    let Some(descriptor) = query_monitor_wallpaper(request.monitor_screen) else {
        *last_key = None;
        return Some(WallpaperResult::Unavailable {
            generation: request.generation,
        });
    };

    let key = WallpaperCacheKey {
        descriptor: descriptor.clone(),
        crop,
    };
    if !request.force_refresh && request.has_current_strip && last_key.as_ref() == Some(&key) {
        return None;
    }

    let Some(rgba) = decode_wallpaper_crop(&descriptor, crop) else {
        *last_key = None;
        return Some(WallpaperResult::Unavailable {
            generation: request.generation,
        });
    };
    *last_key = Some(key);
    Some(WallpaperResult::Ready {
        generation: request.generation,
        dock_rect: request.dock_rect,
        crop_origin: (crop.left, crop.top),
        width: crop_w,
        height: crop_h,
        rgba,
    })
}

/// Returns `true` when a visible non-Explorer child window hosted under
/// `Progman` or a top-level `WorkerW` covers at least half of `screen`
/// (detecting Wallpaper Engine, Lively, and similar dynamic wallpaper hosts).
#[must_use]
pub fn has_dynamic_wallpaper_on(screen: WorkArea) -> bool {
    let screen_w = screen.width();
    let screen_h = screen.height();
    if screen_w <= 0 || screen_h <= 0 {
        return false;
    }
    let progman_class = wide("Progman");
    let Ok(progman) =
        (unsafe { FindWindowW(PCWSTR::from_raw(progman_class.as_ptr()), PCWSTR::null()) })
    else {
        return false;
    };
    let mut shell_pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(progman, Some(&mut shell_pid));
    }
    if shell_pid == 0 {
        return false;
    }

    let mut scan = DynamicWallpaperScan {
        shell_pid,
        screen,
        found: false,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(progman),
            Some(check_dynamic_child),
            LPARAM(std::ptr::from_mut(&mut scan) as isize),
        );
        if !scan.found {
            let _ = EnumWindows(
                Some(check_worker_w_host),
                LPARAM(std::ptr::from_mut(&mut scan) as isize),
            );
        }
    }
    scan.found
}

struct DynamicWallpaperScan {
    shell_pid: u32,
    screen: WorkArea,
    found: bool,
}

const IGNORED_SHELL_CLASSES: [&str; 9] = [
    "SHELLDLL_DefView",
    "SysListView32",
    "FolderView",
    "WorkerW",
    "DirectUIHWND",
    "Sink",
    "SysHeader32",
    "ScrollBar",
    "ToolTips_class32",
];

fn hwnd_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

fn rect_overlaps_half(rect: RECT, screen: WorkArea) -> bool {
    let left = rect.left.max(screen.left);
    let top = rect.top.max(screen.top);
    let right = rect.right.min(screen.right);
    let bottom = rect.bottom.min(screen.bottom);
    let overlap_w = right - left;
    let overlap_h = bottom - top;
    overlap_w > 0
        && overlap_h > 0
        && overlap_w * 2 >= screen.width()
        && overlap_h * 2 >= screen.height()
}

unsafe extern "system" fn check_dynamic_child(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let scan = unsafe { &mut *(lparam.0 as *mut DynamicWallpaperScan) };
    if scan.found {
        return BOOL(0);
    }
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 || pid == scan.shell_pid {
        return BOOL(1);
    }
    let class = hwnd_class_name(hwnd);
    if IGNORED_SHELL_CLASSES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(&class))
    {
        return BOOL(1);
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() && rect_overlaps_half(rect, scan.screen) {
        scan.found = true;
        return BOOL(0);
    }
    BOOL(1)
}

unsafe extern "system" fn check_worker_w_host(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let scan = unsafe { &mut *(lparam.0 as *mut DynamicWallpaperScan) };
    if scan.found {
        return BOOL(0);
    }
    if hwnd_class_name(hwnd).eq_ignore_ascii_case("WorkerW") {
        unsafe {
            let _ = EnumChildWindows(Some(hwnd), Some(check_dynamic_child), lparam);
        }
        if scan.found {
            return BOOL(0);
        }
    }
    BOOL(1)
}

fn rect_to_work_area(rect: RECT) -> WorkArea {
    WorkArea {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn intersection_area(a: WorkArea, b: WorkArea) -> i64 {
    let w = i64::from((a.right.min(b.right) - a.left.max(b.left)).max(0));
    let h = i64::from((a.bottom.min(b.bottom) - a.top.max(b.top)).max(0));
    w * h
}

fn colorref_to_rgb(color: u32) -> [u8; 3] {
    [
        (color & 0xFF) as u8,
        ((color >> 8) & 0xFF) as u8,
        ((color >> 16) & 0xFF) as u8,
    ]
}

fn file_stamp(path: &Path) -> (u128, u64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    (modified_ns, meta.len())
}

fn query_monitor_wallpaper(screen: WorkArea) -> Option<WallpaperDescriptor> {
    query_via_desktop_wallpaper(screen).or_else(|| query_via_legacy_spi(screen))
}

fn query_via_desktop_wallpaper(screen: WorkArea) -> Option<WallpaperDescriptor> {
    let dw: IDesktopWallpaper =
        unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_LOCAL_SERVER) }
            .or_else(|_| unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) })
            .ok()?;
    let count = unsafe { dw.GetMonitorDevicePathCount() }.ok()?;
    let mut span_rect: Option<WorkArea> = None;
    let mut exact_match: Option<(String, WorkArea)> = None;
    let mut best_match: Option<(i64, String, WorkArea)> = None;

    for idx in 0..count {
        let Ok(raw_id) = (unsafe { dw.GetMonitorDevicePathAt(idx) }) else {
            continue;
        };
        let id = CoTaskMemPwstr(raw_id);
        let Ok(rect) = (unsafe { dw.GetMonitorRECT(id.0) }) else {
            continue;
        };
        let area = rect_to_work_area(rect);
        if area.width() <= 0 || area.height() <= 0 {
            continue;
        }
        span_rect = Some(match span_rect {
            Some(prev) => WorkArea {
                left: prev.left.min(area.left),
                top: prev.top.min(area.top),
                right: prev.right.max(area.right),
                bottom: prev.bottom.max(area.bottom),
            },
            None => area,
        });
        let text = id.to_string_lossy();
        if area == screen {
            exact_match = Some((text, area));
        } else {
            let overlap = intersection_area(area, screen);
            if overlap > 0
                && best_match
                    .as_ref()
                    .is_none_or(|(best, _, _)| overlap > *best)
            {
                best_match = Some((overlap, text, area));
            }
        }
    }

    let (monitor_id, monitor_rect) = exact_match
        .or_else(|| best_match.map(|(_, id, area)| (id, area)))
        .or_else(|| Some((String::new(), screen)))?;

    let wide_id = if monitor_id.is_empty() {
        None
    } else {
        Some(wide(&monitor_id))
    };
    let id_param = wide_id
        .as_deref()
        .map_or(PCWSTR::null(), |buf| PCWSTR::from_raw(buf.as_ptr()));
    let raw_path = unsafe { dw.GetWallpaper(id_param) }.ok()?;
    let path_str = CoTaskMemPwstr(raw_path).to_string_lossy();
    let trimmed = path_str.trim();
    let (path, modified_ns, file_len) = if trimmed.is_empty() {
        (None, 0, 0)
    } else {
        let candidate = resolve_wallpaper_file(trimmed)?;
        let (m, len) = file_stamp(&candidate);
        (Some(candidate), m, len)
    };

    let position = unsafe { dw.GetPosition() }
        .map(WallpaperPosition::from)
        .unwrap_or(WallpaperPosition::Fill);
    let bg_rgb = unsafe { dw.GetBackgroundColor() }
        .map(|c| colorref_to_rgb(c.0))
        .unwrap_or([0, 0, 0]);
    let span_rect = span_rect.unwrap_or(monitor_rect);

    Some(WallpaperDescriptor {
        path,
        modified_ns,
        file_len,
        position,
        bg_rgb,
        monitor_rect,
        span_rect,
    })
}

fn query_via_legacy_spi(screen: WorkArea) -> Option<WallpaperDescriptor> {
    let mut buffer = [0u16; 1024];
    unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buffer.len() as u32,
            Some(buffer.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()?;
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..len]);
    let trimmed = text.trim();
    let (path, modified_ns, file_len) = if trimmed.is_empty() {
        (None, 0, 0)
    } else {
        let candidate = resolve_wallpaper_file(trimmed)?;
        let (m, sz) = file_stamp(&candidate);
        (Some(candidate), m, sz)
    };

    let position = read_legacy_wallpaper_position();
    let bg_rgb = read_legacy_background_color();

    Some(WallpaperDescriptor {
        path,
        modified_ns,
        file_len,
        position,
        bg_rgb,
        monitor_rect: screen,
        span_rect: screen,
    })
}

fn resolve_wallpaper_file(trimmed: &str) -> Option<PathBuf> {
    let candidate = PathBuf::from(trimmed);
    if candidate.is_file() {
        return Some(candidate);
    }
    let transcoded = PathBuf::from(crate::shell::expand_environment(
        "%APPDATA%\\Microsoft\\Windows\\Themes\\TranscodedWallpaper",
    ));
    transcoded.is_file().then_some(transcoded)
}

fn read_legacy_wallpaper_position() -> WallpaperPosition {
    let Ok(Some(key)) = RegistryKey::open(HKEY_CURRENT_USER, "Control Panel\\Desktop", KEY_READ)
    else {
        return WallpaperPosition::Fill;
    };
    let tile = key.text("TileWallpaper").ok().flatten().unwrap_or_default();
    if tile.trim() == "1" {
        return WallpaperPosition::Tile;
    }
    let style = key
        .text("WallpaperStyle")
        .ok()
        .flatten()
        .unwrap_or_default();
    match style.trim() {
        "0" => WallpaperPosition::Center,
        "2" => WallpaperPosition::Stretch,
        "6" => WallpaperPosition::Fit,
        "22" => WallpaperPosition::Span,
        _ => WallpaperPosition::Fill,
    }
}

fn read_legacy_background_color() -> [u8; 3] {
    let Ok(Some(key)) = RegistryKey::open(HKEY_CURRENT_USER, "Control Panel\\Colors", KEY_READ)
    else {
        return [0, 0, 0];
    };
    let Some(text) = key.text("Background").ok().flatten() else {
        return [0, 0, 0];
    };
    let mut parts = text
        .split_whitespace()
        .filter_map(|part| part.parse::<u8>().ok());
    let r = parts.next().unwrap_or(0);
    let g = parts.next().unwrap_or(0);
    let b = parts.next().unwrap_or(0);
    [r, g, b]
}

fn solid_rgba(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let pixel = [rgb[0], rgb[1], rgb[2], 255];
    let count = (width as usize).saturating_mul(height as usize);
    let mut out = vec![0u8; count * 4];
    let (chunks, _) = out.as_chunks_mut::<4>();
    for dst in chunks {
        *dst = pixel;
    }
    out
}

fn decode_wallpaper_crop(desc: &WallpaperDescriptor, crop: WorkArea) -> Option<Vec<u8>> {
    let crop_w = crop.width().max(1) as u32;
    let crop_h = crop.height().max(1) as u32;
    let Some(path) = &desc.path else {
        return Some(solid_rgba(crop_w, crop_h, desc.bg_rgb));
    };

    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let wide_path = wide(&path.to_string_lossy());
    let decoder = unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR::from_raw(wide_path.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    }
    .ok()?;
    let frame = unsafe { decoder.GetFrame(0) }.ok()?;
    let converter: IWICFormatConverter = unsafe { factory.CreateFormatConverter() }.ok()?;
    unsafe {
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }
    .ok()?;

    let mut img_w = 0u32;
    let mut img_h = 0u32;
    unsafe { converter.GetSize(&mut img_w, &mut img_h) }.ok()?;
    if img_w == 0 || img_h == 0 {
        return None;
    }

    let (band_x, band_y, band_w, band_h) = if desc.position == WallpaperPosition::Tile {
        if u64::from(img_w).saturating_mul(u64::from(img_h)) > MAX_TILE_IMAGE_PIXELS {
            return None;
        }
        (0, 0, img_w, img_h)
    } else {
        let Some(bounds) = source_band_for_crop(
            img_w,
            img_h,
            desc.monitor_rect,
            desc.span_rect,
            crop,
            desc.position,
        ) else {
            return Some(solid_rgba(crop_w, crop_h, desc.bg_rgb));
        };
        bounds
    };

    let stride = band_w.checked_mul(4)?;
    let byte_len = (stride as usize).checked_mul(band_h as usize)?;
    if byte_len == 0 || byte_len > MAX_BAND_BYTES {
        return None;
    }
    let mut band = vec![0u8; byte_len];
    let wic_rect = WICRect {
        X: band_x as i32,
        Y: band_y as i32,
        Width: band_w as i32,
        Height: band_h as i32,
    };
    unsafe { converter.CopyPixels(&wic_rect, stride, &mut band) }.ok()?;

    Some(sample_wallpaper_crop(
        &band,
        (band_x, band_y, band_w, band_h),
        (img_w, img_h),
        desc.monitor_rect,
        desc.span_rect,
        crop,
        desc.position,
        desc.bg_rgb,
    ))
}

#[derive(Clone, Copy)]
struct PlacementMap {
    origin_x: f64,
    origin_y: f64,
    draw_w: f64,
    draw_h: f64,
    scale_x: f64,
    scale_y: f64,
    clip_bounds: bool,
}

fn placement_map(
    img_w: u32,
    img_h: u32,
    monitor: WorkArea,
    span: WorkArea,
    position: WallpaperPosition,
) -> PlacementMap {
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;
    let mw = monitor.width().max(1) as f64;
    let mh = monitor.height().max(1) as f64;
    match position {
        WallpaperPosition::Fill => {
            let s = (mw / iw).max(mh / ih);
            let draw_w = iw * s;
            let draw_h = ih * s;
            PlacementMap {
                origin_x: monitor.left as f64 + (mw - draw_w) * 0.5,
                origin_y: monitor.top as f64 + (mh - draw_h) * 0.5,
                draw_w,
                draw_h,
                scale_x: s,
                scale_y: s,
                clip_bounds: false,
            }
        }
        WallpaperPosition::Fit => {
            let s = (mw / iw).min(mh / ih);
            let draw_w = iw * s;
            let draw_h = ih * s;
            PlacementMap {
                origin_x: monitor.left as f64 + (mw - draw_w) * 0.5,
                origin_y: monitor.top as f64 + (mh - draw_h) * 0.5,
                draw_w,
                draw_h,
                scale_x: s,
                scale_y: s,
                clip_bounds: true,
            }
        }
        WallpaperPosition::Stretch => PlacementMap {
            origin_x: monitor.left as f64,
            origin_y: monitor.top as f64,
            draw_w: mw,
            draw_h: mh,
            scale_x: mw / iw,
            scale_y: mh / ih,
            clip_bounds: false,
        },
        WallpaperPosition::Center => PlacementMap {
            origin_x: monitor.left as f64 + (mw - iw) * 0.5,
            origin_y: monitor.top as f64 + (mh - ih) * 0.5,
            draw_w: iw,
            draw_h: ih,
            scale_x: 1.0,
            scale_y: 1.0,
            clip_bounds: true,
        },
        WallpaperPosition::Span => {
            let sw = span.width().max(1) as f64;
            let sh = span.height().max(1) as f64;
            let s = (sw / iw).max(sh / ih);
            let draw_w = iw * s;
            let draw_h = ih * s;
            PlacementMap {
                origin_x: span.left as f64 + (sw - draw_w) * 0.5,
                origin_y: span.top as f64 + (sh - draw_h) * 0.5,
                draw_w,
                draw_h,
                scale_x: s,
                scale_y: s,
                clip_bounds: false,
            }
        }
        WallpaperPosition::Tile => PlacementMap {
            origin_x: monitor.left as f64,
            origin_y: monitor.top as f64,
            draw_w: mw,
            draw_h: mh,
            scale_x: 1.0,
            scale_y: 1.0,
            clip_bounds: false,
        },
    }
}

fn source_band_for_crop(
    img_w: u32,
    img_h: u32,
    monitor: WorkArea,
    span: WorkArea,
    crop: WorkArea,
    position: WallpaperPosition,
) -> Option<(u32, u32, u32, u32)> {
    let map = placement_map(img_w, img_h, monitor, span, position);
    let max_x = monitor.right.saturating_sub(1).max(monitor.left);
    let max_y = monitor.bottom.saturating_sub(1).max(monitor.top);
    let sx_min = crop.left.clamp(monitor.left, max_x) as f64 + 0.5;
    let sy_min = crop.top.clamp(monitor.top, max_y) as f64 + 0.5;
    let sx_max = crop.right.saturating_sub(1).clamp(monitor.left, max_x) as f64 + 0.5;
    let sy_max = crop.bottom.saturating_sub(1).clamp(monitor.top, max_y) as f64 + 0.5;

    if map.clip_bounds
        && (sx_max < map.origin_x
            || sx_min >= map.origin_x + map.draw_w
            || sy_max < map.origin_y
            || sy_min >= map.origin_y + map.draw_h)
    {
        return None;
    }

    let u_min = (sx_min - map.origin_x) / map.scale_x - 0.5;
    let u_max = (sx_max - map.origin_x) / map.scale_x - 0.5;
    let v_min = (sy_min - map.origin_y) / map.scale_y - 0.5;
    let v_max = (sy_max - map.origin_y) / map.scale_y - 0.5;

    let x0 = (u_min.floor() as i64 - 1).clamp(0, i64::from(img_w) - 1) as u32;
    let y0 = (v_min.floor() as i64 - 1).clamp(0, i64::from(img_h) - 1) as u32;
    let x1 = (u_max.ceil() as i64 + 2).clamp(i64::from(x0) + 1, i64::from(img_w)) as u32;
    let y1 = (v_max.ceil() as i64 + 2).clamp(i64::from(y0) + 1, i64::from(img_h)) as u32;
    Some((x0, y0, x1 - x0, y1 - y0))
}

#[allow(clippy::too_many_arguments)]
fn sample_wallpaper_crop(
    band: &[u8],
    band_rect: (u32, u32, u32, u32),
    img_size: (u32, u32),
    monitor: WorkArea,
    span: WorkArea,
    crop: WorkArea,
    position: WallpaperPosition,
    bg_rgb: [u8; 3],
) -> Vec<u8> {
    let crop_w = crop.width().max(1) as u32;
    let crop_h = crop.height().max(1) as u32;
    let mut out = vec![0u8; (crop_w as usize) * (crop_h as usize) * 4];
    let (band_x, band_y, band_w, band_h) = band_rect;
    if band_w == 0 || band_h == 0 || img_size.0 == 0 || img_size.1 == 0 {
        return solid_rgba(crop_w, crop_h, bg_rgb);
    }

    let map = placement_map(img_size.0, img_size.1, monitor, span, position);
    let max_mon_x = monitor.right.saturating_sub(1).max(monitor.left);
    let max_mon_y = monitor.bottom.saturating_sub(1).max(monitor.top);
    let iw = img_size.0 as f64;
    let ih = img_size.1 as f64;
    let bw = band_w as usize;
    let bx_max = (band_w - 1) as i64;
    let by_max = (band_h - 1) as i64;

    let sample_band = |ix: usize, iy: usize| -> [u8; 3] {
        let idx = (iy * bw + ix) * 4;
        [band[idx], band[idx + 1], band[idx + 2]]
    };

    for dy in 0..crop_h {
        let sy_screen = (crop.top + dy as i32).clamp(monitor.top, max_mon_y) as f64 + 0.5;
        let row_out = (dy as usize) * (crop_w as usize) * 4;
        for dx in 0..crop_w {
            let sx_screen = (crop.left + dx as i32).clamp(monitor.left, max_mon_x) as f64 + 0.5;
            let dst = row_out + (dx as usize) * 4;

            let (p00, p10, p01, p11, fx, fy) = if position == WallpaperPosition::Tile {
                let u = (sx_screen - map.origin_x - 0.5).rem_euclid(iw);
                let v = (sy_screen - map.origin_y - 0.5).rem_euclid(ih);
                let x0 = u.floor() as u32 % img_size.0;
                let y0 = v.floor() as u32 % img_size.1;
                let x1 = (x0 + 1) % img_size.0;
                let y1 = (y0 + 1) % img_size.1;
                (
                    sample_band(x0 as usize, y0 as usize),
                    sample_band(x1 as usize, y0 as usize),
                    sample_band(x0 as usize, y1 as usize),
                    sample_band(x1 as usize, y1 as usize),
                    u - u.floor(),
                    v - v.floor(),
                )
            } else {
                if map.clip_bounds
                    && (sx_screen < map.origin_x
                        || sx_screen >= map.origin_x + map.draw_w
                        || sy_screen < map.origin_y
                        || sy_screen >= map.origin_y + map.draw_h)
                {
                    out[dst] = bg_rgb[0];
                    out[dst + 1] = bg_rgb[1];
                    out[dst + 2] = bg_rgb[2];
                    out[dst + 3] = 255;
                    continue;
                }
                let u = ((sx_screen - map.origin_x) / map.scale_x - 0.5)
                    .clamp(0.0, (img_size.0 - 1) as f64);
                let v = ((sy_screen - map.origin_y) / map.scale_y - 0.5)
                    .clamp(0.0, (img_size.1 - 1) as f64);
                let lx = u - f64::from(band_x);
                let ly = v - f64::from(band_y);
                let x0 = (lx.floor() as i64).clamp(0, bx_max) as usize;
                let y0 = (ly.floor() as i64).clamp(0, by_max) as usize;
                let x1 = (x0 + 1).min(band_w as usize - 1);
                let y1 = (y0 + 1).min(band_h as usize - 1);
                (
                    sample_band(x0, y0),
                    sample_band(x1, y0),
                    sample_band(x0, y1),
                    sample_band(x1, y1),
                    (lx - lx.floor()).clamp(0.0, 1.0),
                    (ly - ly.floor()).clamp(0.0, 1.0),
                )
            };

            let inv_fx = 1.0 - fx;
            let inv_fy = 1.0 - fy;
            for c in 0..3 {
                let top = f64::from(p00[c]) * inv_fx + f64::from(p10[c]) * fx;
                let bot = f64::from(p01[c]) * inv_fx + f64::from(p11[c]) * fx;
                out[dst + c] = (top * inv_fy + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            out[dst + 3] = 255;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image(width: u32, height: u32) -> Vec<u8> {
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let idx = ((y * width + x) * 4) as usize;
                rgba[idx] = ((x * 255) / width.max(1)) as u8;
                rgba[idx + 1] = ((y * 255) / height.max(1)) as u8;
                rgba[idx + 2] = 180;
                rgba[idx + 3] = 255;
            }
        }
        rgba
    }

    #[test]
    fn sample_wallpaper_crop_handles_all_positions_and_negative_monitors() {
        let img = test_image(100, 50);
        let mon = WorkArea {
            left: -200,
            top: 0,
            right: 0,
            bottom: 200,
        };
        let span = WorkArea {
            left: -200,
            top: 0,
            right: 200,
            bottom: 200,
        };
        let bg = [11, 22, 33];

        for pos in [
            WallpaperPosition::Fill,
            WallpaperPosition::Fit,
            WallpaperPosition::Stretch,
            WallpaperPosition::Center,
            WallpaperPosition::Span,
            WallpaperPosition::Tile,
        ] {
            let crop = WorkArea {
                left: -150,
                top: 80,
                right: -50,
                bottom: 120,
            };
            let band = if pos == WallpaperPosition::Tile {
                (0, 0, 100, 50)
            } else {
                source_band_for_crop(100, 50, mon, span, crop, pos).unwrap_or((0, 0, 100, 50))
            };
            let sampled = sample_wallpaper_crop(&img, band, (100, 50), mon, span, crop, pos, bg);
            assert_eq!(sampled.len(), 100 * 40 * 4);
            assert!(sampled.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        }

        // Fit leaves top margin filled with background color on a tall monitor.
        let top_margin = WorkArea {
            left: -120,
            top: 0,
            right: -80,
            bottom: 10,
        };
        let sampled = sample_wallpaper_crop(
            &img,
            (0, 0, 100, 50),
            (100, 50),
            mon,
            span,
            top_margin,
            WallpaperPosition::Fit,
            bg,
        );
        assert_eq!(&sampled[0..4], &[11, 22, 33, 255]);
        assert!(
            source_band_for_crop(100, 50, mon, span, top_margin, WallpaperPosition::Fit).is_none()
        );

        // Center leaves far-left margin filled with background color.
        let left_margin = WorkArea {
            left: -200,
            top: 90,
            right: -190,
            bottom: 100,
        };
        let centered = sample_wallpaper_crop(
            &img,
            (0, 0, 100, 50),
            (100, 50),
            mon,
            span,
            left_margin,
            WallpaperPosition::Center,
            bg,
        );
        assert_eq!(&centered[0..4], &[11, 22, 33, 255]);

        // Solid color fallback produces opaque bg bytes.
        let solid = solid_rgba(8, 4, bg);
        assert_eq!(solid.len(), 128);
        assert!(
            solid
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [11, 22, 33, 255])
        );
    }

    #[test]
    fn sample_wallpaper_crop_tile_wraps_cleanly() {
        let mut img = vec![0u8; 4 * 4 * 4];
        // Pixel (0, 0) red, (3, 0) blue.
        img[0..4].copy_from_slice(&[250, 0, 0, 255]);
        img[3 * 4..4 * 4].copy_from_slice(&[0, 0, 250, 255]);
        let mon = WorkArea {
            left: 0,
            top: 0,
            right: 20,
            bottom: 20,
        };
        let crop = WorkArea {
            left: 4,
            top: 0,
            right: 8,
            bottom: 1,
        };
        let sampled = sample_wallpaper_crop(
            &img,
            (0, 0, 4, 4),
            (4, 4),
            mon,
            mon,
            crop,
            WallpaperPosition::Tile,
            [0, 0, 0],
        );
        assert_eq!(&sampled[0..4], &[250, 0, 0, 255]);
        assert_eq!(&sampled[3 * 4..4 * 4], &[0, 0, 250, 255]);
    }

    #[test]
    fn decode_windows_bloom_crop_via_wic_if_present() {
        let path = PathBuf::from("C:\\Windows\\Web\\Wallpaper\\Windows\\img19.jpg");
        if !path.is_file() {
            return;
        }
        let _com = ComGuard::sta();
        let desc = WallpaperDescriptor {
            path: Some(path),
            modified_ns: 0,
            file_len: 0,
            position: WallpaperPosition::Fill,
            bg_rgb: [0, 0, 0],
            monitor_rect: WorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            span_rect: WorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
        };
        let crop = WorkArea {
            left: 460,
            top: 940,
            right: 1460,
            bottom: 1060,
        };
        let rgba = decode_wallpaper_crop(&desc, crop).expect("WIC crop");
        assert_eq!(rgba.len(), 1000 * 120 * 4);
        assert!(rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        assert!(rgba.as_chunks::<4>().0.iter().any(|px| px[2] > 40));
    }
}
