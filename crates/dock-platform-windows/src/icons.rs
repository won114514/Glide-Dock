//! Icon extraction on a dedicated STA thread.
//!
//! Shell calls can block for hundreds of milliseconds (network paths, damaged
//! shortcuts). Requests and decoded results share a bounded queue. Only the
//! worker waits for space, and one posted `WM_ICON_READY` wakes the UI.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dock_core::LockRecover;
use windows::Win32::Foundation::{GENERIC_READ, HINSTANCE, HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
    SelectObject,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPRGBA, IWICBitmapFrameDecode,
    IWICBitmapScaler, IWICBitmapSource, IWICFormatConverter, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoFreeUnusedLibrariesEx, IBindCtx,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHDefExtractIconW, SIIGBF,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DI_IMAGE, DI_MASK, DestroyIcon, DispatchMessageW, DrawIconEx, HICON, IMAGE_ICON,
    LR_DEFAULTCOLOR, LoadImageW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, TranslateMessage,
    WM_APP,
};
use windows::core::PCWSTR;

use crate::com::ComGuard;
use crate::error::{PlatformError, Result};
use crate::icon_cache::IconCache;
use crate::window::wide;

/// Posted to the dock window whenever an icon result is ready.
pub const WM_ICON_READY: u32 = WM_APP + 1;

/// Premultiplied RGBA icon bitmap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Premultiplied RGBA pixels.
    pub rgba: Vec<u8>,
}

impl IconImage {
    /// Encodes this premultiplied icon bitmap into a straight-alpha PNG data URL
    /// suitable for browser `<img>` elements.
    #[must_use]
    pub fn to_png_data_url(&self) -> String {
        if self.width == 0 || self.height == 0 || self.rgba.is_empty() {
            return String::new();
        }
        let png = encode_straight_png(&self.rgba, self.width, self.height);
        let mut url = String::from("data:image/png;base64,");
        encode_base64_into(&png, &mut url);
        url
    }
}

/// A request sent to the icon worker.
#[derive(Debug, Clone)]
pub struct IconRequest {
    /// Dock item id this icon belongs to.
    pub item_id: u32,
    /// Candidate paths in priority order.
    pub paths: Vec<String>,
    /// Desired edge length in pixels.
    pub size: u32,
    /// Configuration generation; stale results are discarded by the caller.
    pub generation: u64,
    /// Bypass the disk cache so a changed shell state (full/empty Recycle Bin)
    /// is re-extracted instead of served from the virtual-path TTL entry.
    pub force: bool,
}

/// The worker's answer.
#[derive(Debug, Clone)]
pub struct IconResult {
    /// Dock item id.
    pub item_id: u32,
    /// Configuration generation echoed from the request.
    pub generation: u64,
    /// Extracted image, when successful.
    pub image: Option<IconImage>,
    /// Failure description.
    pub error: Option<String>,
}

/// Maximum number of pending icon requests kept in the worker queue.
const MAX_ICON_QUEUE: usize = 256;
// At most 4 MiB of queued 256x256 RGBA icons at the Dock's largest bucket.
const MAX_READY_ICONS: usize = 16;
/// Hard upper bound for any extracted icon edge after downscaling.
const MAX_EXTRACTED_ICON_EDGE: u32 = 512;

struct IconQueueState {
    pending: VecDeque<IconRequest>,
    in_flight: Option<u32>,
    ready: Vec<(IconResult, Option<String>)>,
    notified: bool,
    current_generation: u64,
    closed: bool,
}

impl IconQueueState {
    fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            in_flight: None,
            ready: Vec::new(),
            notified: false,
            current_generation: 0,
            closed: false,
        }
    }

    fn set_generation(&mut self, generation: u64) {
        if generation != self.current_generation {
            self.in_flight = None;
            self.pending.retain(|req| req.generation == generation);
            self.ready.clear();
            self.notified = false;
        }
        self.current_generation = generation;
    }

    fn cancel(&mut self, item_id: u32) {
        self.pending.retain(|req| req.item_id != item_id);
        self.ready.retain(|(result, _)| result.item_id != item_id);
        if self.ready.is_empty() {
            self.notified = false;
        }
        if self.in_flight == Some(item_id) {
            self.in_flight = None;
        }
    }

    fn begin_next(&mut self) -> Option<IconRequest> {
        if self.ready.len() >= MAX_READY_ICONS {
            return None;
        }
        let request = self.pending.pop_front()?;
        self.in_flight = Some(request.item_id);
        Some(request)
    }

    fn complete(&mut self, result: IconResult, paths: Vec<String>) {
        // A generation change, removal or forced refresh may race extraction.
        if self.in_flight.take() == Some(result.item_id) && !self.closed {
            self.ready.push((result, paths.into_iter().next()));
        }
    }

    fn notify_if_needed(&mut self, post: impl FnOnce() -> bool) -> bool {
        if !self.ready.is_empty() && !self.notified {
            self.notified = post();
            return self.notified;
        }
        true
    }

    fn drain(&mut self) -> Vec<(IconResult, Option<String>)> {
        self.notified = false;
        std::mem::take(&mut self.ready)
    }

    fn push(&mut self, request: IconRequest) {
        if self.closed || request.generation < self.current_generation {
            return;
        }
        if request.force {
            self.cancel(request.item_id);
        }
        if let Some(existing) = self
            .pending
            .iter_mut()
            .find(|entry| entry.item_id == request.item_id)
        {
            // Keep the newest request (or preserve `force` if same generation).
            if request.generation >= existing.generation {
                let keep_force =
                    request.force || (request.generation == existing.generation && existing.force);
                *existing = IconRequest {
                    force: keep_force,
                    ..request
                };
            }
            return;
        }
        while self.pending.len() >= MAX_ICON_QUEUE {
            let current_gen = self.current_generation;
            if let Some(pos) = self.pending.iter().position(|r| r.generation < current_gen) {
                self.pending.remove(pos);
            } else {
                self.pending.pop_front();
            }
        }
        self.pending.push_back(request);
    }

    fn fill_viewport(
        &mut self,
        requests: &mut impl Iterator<Item = (u32, Vec<String>)>,
        size: u32,
        replace: bool,
    ) {
        if replace {
            // A forced Shell refresh must survive a scroll or relayout.
            self.pending.retain(|job| job.force);
        }
        // The caller visits each viewport ID exactly once, including across
        // batches. Only outstanding forced jobs can overlap this traversal.
        let forced: Vec<_> = self
            .pending
            .iter()
            .filter(|job| job.force)
            .map(|job| job.item_id)
            .collect();
        // Keep one slot for the Dock's stateful Recycle Bin refresh so it
        // cannot evict the first visible request on very wide displays.
        let limit = MAX_ICON_QUEUE - usize::from(forced.is_empty());
        while self.pending.len() < limit {
            let Some((item_id, paths)) = requests.next() else {
                break;
            };
            if self.in_flight == Some(item_id)
                || self
                    .ready
                    .iter()
                    .any(|(result, _)| result.item_id == item_id)
                || forced.contains(&item_id)
            {
                continue;
            }
            self.pending.push_back(IconRequest {
                item_id,
                paths,
                size,
                generation: self.current_generation,
                force: false,
            });
        }
    }
}

/// Handle to the icon worker thread.
pub struct IconService {
    queue: Arc<(Mutex<IconQueueState>, Condvar)>,
}

impl Drop for IconService {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.queue;
        let mut state = lock.lock_recover();
        state.closed = true;
        state.pending.clear();
        state.ready.clear();
        cvar.notify_all();
    }
}

impl IconService {
    /// Spawns the worker backed by an optional disk cache directory.
    #[must_use]
    pub fn with_cache_dir(hwnd: HWND, cache_dir: Option<PathBuf>) -> Self {
        let queue = Arc::new((Mutex::new(IconQueueState::new()), Condvar::new()));
        let worker_queue = Arc::clone(&queue);
        let hwnd_value = hwnd.0 as isize;
        let spawn_result = thread::Builder::new()
            .name("glide-dock-icons".to_string())
            .spawn(move || {
                let cache = cache_dir.map(IconCache::new);
                let mut com: Option<ComGuard> = None;
                let mut com_idle_since: Option<Instant> = None;
                let (lock, cvar) = &*worker_queue;
                loop {
                    if com.is_some() {
                        pump_sta_messages();
                    }
                    let mut state = lock.lock_recover();
                    if state.closed {
                        return;
                    }
                    // Only latch a successful post. Even if this is the last
                    // result, retry a full Win32 message queue after a delay.
                    if !state.notify_if_needed(|| unsafe {
                        PostMessageW(
                            Some(HWND(hwnd_value as *mut c_void)),
                            WM_ICON_READY,
                            WPARAM(0),
                            LPARAM(0),
                        )
                        .is_ok()
                    }) {
                        drop(state);
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    if let Some(request) = state.begin_next() {
                        drop(state);
                        let (result, used_com) =
                            process_request(&request, cache.as_ref(), &mut com);
                        if used_com || com_idle_since.is_some() {
                            com_idle_since = Some(Instant::now());
                        }
                        lock.lock_recover().complete(result, request.paths);
                        continue;
                    }

                    // Pump Shell callbacks while waiting for new work or
                    // result space. Go back to an indefinite wait after trim.
                    if let Some(since) = com_idle_since {
                        if since.elapsed() >= Duration::from_secs(2) {
                            drop(state);
                            unsafe { CoFreeUnusedLibrariesEx(0, Some(0)) };
                            com_idle_since = None;
                        } else {
                            drop(cvar.wait_timeout(state, Duration::from_millis(50)));
                        }
                    } else {
                        drop(cvar.wait(state));
                    }
                }
            });
        if let Err(error) = spawn_result {
            tracing::error!(%error, "failed to spawn icon worker");
        }
        Self { queue }
    }

    /// Invalidates pending, in-flight and undelivered icons in one operation.
    pub fn set_generation(&self, generation: u64) {
        let (lock, cvar) = &*self.queue;
        lock.lock_recover().set_generation(generation);
        cvar.notify_one();
    }

    /// Cancels pending, in-flight and undelivered icons for an item.
    pub fn cancel(&self, item_id: u32) {
        let (lock, cvar) = &*self.queue;
        lock.lock_recover().cancel(item_id);
        cvar.notify_one();
    }

    /// Queues an icon extraction, coalescing duplicate pending requests for the same item.
    pub fn request(&self, item_id: u32, paths: Vec<String>, size: u32, generation: u64) {
        self.enqueue(IconRequest {
            item_id,
            paths,
            size,
            generation,
            force: false,
        });
    }

    /// Queues an extraction that ignores the disk cache, for state-driven icons.
    pub fn request_fresh(&self, item_id: u32, paths: Vec<String>, size: u32, generation: u64) {
        self.enqueue(IconRequest {
            item_id,
            paths,
            size,
            generation,
            force: true,
        });
    }

    fn enqueue(&self, request: IconRequest) {
        let (lock, cvar) = &*self.queue;
        lock.lock_recover().push(request);
        cvar.notify_one();
    }

    /// Submits unique missing icons, visible first, up to the available space.
    /// Replace old prefetch jobs when the viewport changes. Resume the iterator
    /// after a drain for viewports that exceed the request limit.
    pub fn fill_viewport(
        &self,
        requests: &mut impl Iterator<Item = (u32, Vec<String>)>,
        size: u32,
        replace: bool,
    ) {
        let (lock, cvar) = &*self.queue;
        lock.lock_recover().fill_viewport(requests, size, replace);
        cvar.notify_one();
    }

    /// Drains the current batch and wakes a worker waiting for result space.
    #[must_use]
    pub fn drain(&self) -> Vec<IconResult> {
        self.drain_with_sources()
            .into_iter()
            .map(|(result, _)| result)
            .collect()
    }

    /// Drains each result with its first requested path for bitmap sharing.
    /// This key is the same for disk hits and fallback extractions.
    #[must_use]
    pub fn drain_with_sources(&self) -> Vec<(IconResult, Option<String>)> {
        let (lock, cvar) = &*self.queue;
        let results = lock.lock_recover().drain();
        cvar.notify_one();
        results
    }
}

/// Dispatches pending thread messages so Shell COM callbacks can run while the
/// worker waits; a blocked STA apartment can otherwise deadlock the shell.
fn pump_sta_messages() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn process_request(
    request: &IconRequest,
    cache: Option<&IconCache>,
    com: &mut Option<ComGuard>,
) -> (IconResult, bool) {
    if let Some(cache) = cache
        && !request.force
        && let Some(image) = cache.load(&request.paths, request.size)
    {
        return (
            IconResult {
                item_id: request.item_id,
                generation: request.generation,
                image: Some(image),
                error: None,
            },
            false,
        );
    }

    let _ = com.get_or_insert_with(ComGuard::sta);
    for path in &request.paths {
        if path.trim().is_empty() {
            continue;
        }
        match extract_icon(path, request.size) {
            Ok(image) => {
                if let Some(cache) = cache {
                    cache.save(&request.paths, request.size, &image);
                }
                tracing::debug!(
                    item = request.item_id,
                    path,
                    size = request.size,
                    "icon extracted"
                );
                return (
                    IconResult {
                        item_id: request.item_id,
                        generation: request.generation,
                        image: Some(image),
                        error: None,
                    },
                    true,
                );
            }
            Err(error) => {
                tracing::debug!(item = request.item_id, path, %error, "icon extraction failed");
            }
        }
    }
    (
        IconResult {
            item_id: request.item_id,
            generation: request.generation,
            image: None,
            error: Some("no candidate path produced an icon".to_string()),
        },
        true,
    )
}

/// Loads a size of the icon group that `build.rs` embeds in this executable, for
/// the app's own window, tray and taskbar icons.
///
/// A `width`/`height` of 0 lets the system pick the closest available frame. The
/// caller owns the handle and must keep it alive while a window or tray entry
/// still references it.
///
/// Preferred over `ExtractAssociatedIconW` and `ExtractIconExW`, which resolve the
/// shell association for the exe path and can return a mask-only icon whose
/// transparent area Windows then paints as an opaque white tile.
pub fn load_icon_resource(width: i32, height: i32) -> Option<HICON> {
    let module = unsafe { GetModuleHandleW(None) }.ok()?;
    // `MAKEINTRESOURCEW(1)`: winres names the embedded icon group with id 1, and
    // that macro is only a string pointer holding an id below 0xFFFF. windows-rs
    // ships no binding for it, so the value is an encoded id, never dereferenced.
    #[allow(clippy::manual_dangling_ptr)]
    let name = PCWSTR(1 as *const u16);
    let handle = unsafe {
        LoadImageW(
            Some(HINSTANCE(module.0)),
            name,
            IMAGE_ICON,
            width,
            height,
            LR_DEFAULTCOLOR,
        )
    }
    .ok()?;
    let icon = HICON(handle.0);
    (!icon.is_invalid()).then_some(icon)
}

/// Maximum allowed file size when decoding a standalone icon image (16 MiB).
const MAX_ICON_IMAGE_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum allowed decoded single-frame width or height in pixels.
const MAX_ICON_SOURCE_DIM: u32 = 8192;

/// Clamps RGB channels so premultiplied invariants (`r, g, b <= a`) always hold.
fn clamp_premultiplied_rgba(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3];
        px[0] = px[0].min(a);
        px[1] = px[1].min(a);
        px[2] = px[2].min(a);
    }
}

/// Decodes a local bitmap or icon container (`.png`, `.ico`, `.webp`, `.jpg`,
/// `.jpeg`, `.bmp`) into a premultiplied RGBA [`IconImage`] via Windows Imaging
/// Component (WIC).
///
/// For multi-frame `.ico` files this inspects every frame and selects the
/// sharpest frame `>= size` (or the largest available frame when all are
/// smaller) instead of blindly reading frame `0`.
pub fn decode_image_file(path: &Path, size: u32) -> Result<IconImage> {
    decode_image_file_inner(path, size, false)
}

fn decode_image_file_inner(path: &Path, size: u32, allow_upscale: bool) -> Result<IconImage> {
    let meta = std::fs::metadata(path)
        .map_err(|error| PlatformError::Icon(format!("cannot read icon metadata: {error}")))?;
    if !meta.is_file() {
        return Err(PlatformError::Icon("icon path is not a file".to_string()));
    }
    if meta.len() == 0 || meta.len() > MAX_ICON_IMAGE_FILE_BYTES {
        return Err(PlatformError::Icon(format!(
            "icon file size {} exceeds 16 MiB limit",
            meta.len()
        )));
    }
    let target_edge = size.clamp(1, MAX_EXTRACTED_ICON_EDGE);

    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| PlatformError::com(&error))?;
    let wide_path = wide(&path.to_string_lossy());
    let decoder = unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR::from_raw(wide_path.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    }
    .map_err(|error| PlatformError::icon(&error))?;

    let frame_count = unsafe { decoder.GetFrameCount() }
        .map_err(|error| PlatformError::icon(&error))?
        .max(1);
    let mut best: Option<(u8, u32, u32, u32, IWICBitmapFrameDecode)> = None;
    for idx in 0..frame_count {
        let Ok(frame) = (unsafe { decoder.GetFrame(idx) }) else {
            continue;
        };
        let (mut w, mut h) = (0u32, 0u32);
        if unsafe { frame.GetSize(&mut w, &mut h) }.is_err() || w == 0 || h == 0 {
            continue;
        }
        let max_dim = w.max(h);
        // Prefer the smallest frame >= target_edge (rank 0); otherwise the
        // largest frame below target_edge (rank 1).
        let (rank, metric) = if max_dim >= target_edge {
            (0u8, max_dim)
        } else {
            (1u8, u32::MAX - max_dim)
        };
        let replace = match &best {
            None => true,
            Some((best_rank, best_metric, best_w, best_h, _)) => {
                (rank, metric) < (*best_rank, *best_metric)
                    || ((rank, metric) == (*best_rank, *best_metric)
                        && (w as u64 * h as u64) > (*best_w as u64 * *best_h as u64))
            }
        };
        if replace {
            best = Some((rank, metric, w, h, frame));
        }
    }

    let Some((_, _, src_w, src_h, frame)) = best else {
        return Err(PlatformError::Icon(
            "image contains no readable frames".to_string(),
        ));
    };
    if src_w > MAX_ICON_SOURCE_DIM || src_h > MAX_ICON_SOURCE_DIM {
        return Err(PlatformError::Icon(format!(
            "image dimensions {src_w}x{src_h} exceed {MAX_ICON_SOURCE_DIM}px limit"
        )));
    }

    // Convert to premultiplied RGBA before scaling so transparent boundaries
    // do not bleed RGB values from zero-alpha pixels into dark halos.
    let converter: IWICFormatConverter =
        unsafe { factory.CreateFormatConverter() }.map_err(|error| PlatformError::icon(&error))?;
    unsafe {
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }
    .map_err(|error| PlatformError::icon(&error))?;

    let max_src = src_w.max(src_h);
    let needs_scale = if allow_upscale {
        max_src != target_edge
    } else {
        max_src > target_edge
    };
    let source: IWICBitmapSource = if needs_scale {
        let scale = target_edge as f32 / max_src as f32;
        let (dst_w, dst_h) = if src_w >= src_h {
            (
                target_edge,
                ((src_h as f32 * scale).round() as u32).clamp(1, target_edge),
            )
        } else {
            (
                ((src_w as f32 * scale).round() as u32).clamp(1, target_edge),
                target_edge,
            )
        };
        let scaler: IWICBitmapScaler =
            unsafe { factory.CreateBitmapScaler() }.map_err(|error| PlatformError::icon(&error))?;
        unsafe {
            scaler.Initialize(
                &converter,
                dst_w,
                dst_h,
                WICBitmapInterpolationModeHighQualityCubic,
            )
        }
        .map_err(|error| PlatformError::icon(&error))?;
        windows_core::Interface::cast(&scaler).map_err(|error| PlatformError::com(&error))?
    } else {
        windows_core::Interface::cast(&converter).map_err(|error| PlatformError::com(&error))?
    };

    let (mut out_w, mut out_h) = (0u32, 0u32);
    unsafe { source.GetSize(&mut out_w, &mut out_h) }
        .map_err(|error| PlatformError::icon(&error))?;
    if out_w == 0
        || out_h == 0
        || out_w > MAX_EXTRACTED_ICON_EDGE
        || out_h > MAX_EXTRACTED_ICON_EDGE
    {
        return Err(PlatformError::Icon(format!(
            "decoded icon dimensions {out_w}x{out_h} are out of range"
        )));
    }
    let stride = out_w
        .checked_mul(4)
        .ok_or_else(|| PlatformError::Icon("icon stride overflow".to_string()))?;
    let total_bytes = (stride as usize)
        .checked_mul(out_h as usize)
        .ok_or_else(|| PlatformError::Icon("icon buffer overflow".to_string()))?;
    let mut rgba = vec![0u8; total_bytes];
    unsafe { source.CopyPixels(std::ptr::null(), stride, &mut rgba) }
        .map_err(|error| PlatformError::icon(&error))?;
    clamp_premultiplied_rgba(&mut rgba);

    Ok(IconImage {
        width: out_w,
        height: out_h,
        rgba,
    })
}

fn extract_shell_item_image(path: &str, size: u32) -> Result<IconImage> {
    let wide_path = wide(path);
    let item: IShellItemImageFactory = unsafe {
        SHCreateItemFromParsingName(PCWSTR::from_raw(wide_path.as_ptr()), None::<&IBindCtx>)
    }
    .map_err(|error| PlatformError::com(&error))?;

    let mut flags = SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0;
    // For directories the default GetImage may return a folder *thumbnail*
    // rendered on an opaque black tile (and cache it), so force the
    // transparent shell icon instead. Namespace items (`shell:::{GUID}`) have no
    // thumbnail at all and must take the same path. Skip the stat for remote
    // paths: a disconnected network drive would block this worker for seconds.
    if crate::icon_cache::is_virtual_shell_path(path)
        || (!crate::shell::is_remote_path(path) && Path::new(path).is_dir())
    {
        flags |= SIIGBF_ICONONLY.0;
    }
    let hbitmap = unsafe {
        item.GetImage(
            SIZE {
                cx: size as i32,
                cy: size as i32,
            },
            SIIGBF(flags),
        )
    }
    .map_err(|error| PlatformError::icon(&error))?;

    let image = hbitmap_to_image(hbitmap);
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));
    }
    image
}

/// Extracts a single icon, honouring an `icon_location` resource index and
/// decoding local image files directly via WIC.
pub fn extract_icon(path: &str, size: u32) -> Result<IconImage> {
    if let Some((file, index)) = crate::icon_cache::split_icon_location(path) {
        return extract_icon_at(file, index, size);
    }
    if !crate::icon_cache::is_virtual_shell_path(path) && !crate::shell::is_remote_path(path) {
        let local_path = Path::new(path);
        if let Some(ext) = local_path.extension().and_then(|e| e.to_str())
            && dock_core::is_supported_icon_image_extension(ext)
        {
            match decode_image_file(local_path, size) {
                Ok(image) => return Ok(image),
                Err(error) if ext.eq_ignore_ascii_case("ico") => {
                    tracing::debug!(path, %error, "WIC ico decode failed; falling back to Shell");
                    if let Ok(image) = extract_icon_at(path, 0, size) {
                        return Ok(image);
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
    }
    extract_shell_item_image(path, size)
        .map(|img| downscale_if_oversized(img, size.clamp(1, MAX_EXTRACTED_ICON_EDGE)))
}

/// Extracts a crisp thumbnail whose longer edge exactly equals `target_edge`
/// physical pixels (clamped to `1..=512`), sourcing high-resolution Shell/icon
/// frames (`128..=256` px) and resampling in premultiplied RGBA so software
/// UI renderers can blit 1:1 without nearest-neighbor aliasing.
pub fn extract_icon_thumbnail(path: &str, target_edge: u32) -> Result<IconImage> {
    let target_edge = target_edge.clamp(1, MAX_EXTRACTED_ICON_EDGE);
    let fetch_size = target_edge.saturating_mul(2).clamp(128, 256);
    if let Some((file, index)) = crate::icon_cache::split_icon_location(path) {
        return extract_icon_at_raw(file, index, fetch_size)
            .map(|img| resize_icon_to_fit(img, target_edge));
    }
    if !crate::icon_cache::is_virtual_shell_path(path) && !crate::shell::is_remote_path(path) {
        let local_path = Path::new(path);
        if let Some(ext) = local_path.extension().and_then(|e| e.to_str())
            && dock_core::is_supported_icon_image_extension(ext)
        {
            match decode_image_file_inner(local_path, target_edge, true) {
                Ok(image) => return Ok(image),
                Err(error) if ext.eq_ignore_ascii_case("ico") => {
                    tracing::debug!(path, %error, "WIC ico decode failed; falling back to Shell");
                    if let Ok(image) = extract_icon_at_raw(path, 0, fetch_size) {
                        return Ok(resize_icon_to_fit(image, target_edge));
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
    }
    extract_shell_item_image(path, fetch_size).map(|img| resize_icon_to_fit(img, target_edge))
}

/// Extracts a specific icon resource from a container (`.ico`, `.exe`, `.dll`).
///
/// `IShellItemImageFactory` cannot address an index, so this goes through
/// `SHDefExtractIconW` and draws the result into a 32bpp DIB section: reading an
/// icon's colour bitmap directly loses its alpha channel.
fn extract_icon_at(file: &str, index: i32, size: u32) -> Result<IconImage> {
    extract_icon_at_raw(file, index, size)
        .map(|img| downscale_if_oversized(img, size.clamp(1, MAX_EXTRACTED_ICON_EDGE)))
}

fn extract_icon_at_raw(file: &str, index: i32, size: u32) -> Result<IconImage> {
    let wide_file = wide(file);
    let mut large = HICON::default();
    let mut small = HICON::default();
    // MAKELONG(large, small): request both sizes so either handle is usable.
    let packed_size = (size << 16) | size;
    unsafe {
        SHDefExtractIconW(
            PCWSTR::from_raw(wide_file.as_ptr()),
            index,
            0,
            Some(&mut large),
            Some(&mut small),
            packed_size,
        )
    }
    .ok()
    .map_err(|error| PlatformError::icon(&error))?;

    let icon = if !large.is_invalid() { large } else { small };
    if icon.is_invalid() {
        unsafe {
            let _ = DestroyIcon(large);
            let _ = DestroyIcon(small);
        }
        return Err(PlatformError::Icon(format!(
            "no icon resource {index} in {file}"
        )));
    }

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            biSizeImage: size * size * 4,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let screen_dc = unsafe { GetDC(None) };
    let dib =
        unsafe { CreateDIBSection(Some(screen_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) };
    let image = match dib {
        Ok(dib) if !bits.is_null() => {
            let memory_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
            let previous = unsafe { SelectObject(memory_dc, HGDIOBJ(dib.0)) };
            let drawn = unsafe {
                DrawIconEx(
                    memory_dc,
                    0,
                    0,
                    icon,
                    size as i32,
                    size as i32,
                    0,
                    None,
                    DI_MASK | DI_IMAGE,
                )
            };
            let result = if drawn.is_ok() {
                let buffer = unsafe {
                    std::slice::from_raw_parts(bits.cast::<u8>(), (size * size * 4) as usize)
                };
                Ok(normalize_bgra_in_place(buffer.to_vec(), size, size))
            } else {
                Err(PlatformError::Icon(format!(
                    "DrawIconEx failed for {file},{index}"
                )))
            };
            unsafe {
                SelectObject(memory_dc, previous);
                let _ = DeleteDC(memory_dc);
                let _ = DeleteObject(HGDIOBJ(dib.0));
            }
            result
        }
        _ => Err(PlatformError::Icon(format!(
            "CreateDIBSection failed for {file},{index}"
        ))),
    };
    unsafe {
        let _ = ReleaseDC(None, screen_dc);
        let _ = DestroyIcon(large);
        let _ = DestroyIcon(small);
    }
    image
}

/// Resizes a premultiplied-RGBA icon bitmap so its longer edge matches
/// `target_edge` (clamped to `1..=512`) while preserving aspect ratio.
///
/// Uses a two-pass separable Lanczos filter in floating-point premultiplied
/// space to avoid stair-stepping and dark alpha halos during both downscaling
/// and upscaling.
#[must_use]
pub fn resize_icon_to_fit(mut image: IconImage, target_edge: u32) -> IconImage {
    let target_edge = target_edge.clamp(1, MAX_EXTRACTED_ICON_EDGE);
    if image.width == 0 || image.height == 0 {
        return image;
    }
    let max_src = image.width.max(image.height);
    if max_src == target_edge {
        clamp_premultiplied_rgba(&mut image.rgba);
        return image;
    }
    let scale = target_edge as f32 / max_src as f32;
    let (dst_w, dst_h) = if image.width >= image.height {
        (
            target_edge,
            ((image.height as f32 * scale).round() as u32).clamp(1, target_edge),
        )
    } else {
        (
            ((image.width as f32 * scale).round() as u32).clamp(1, target_edge),
            target_edge,
        )
    };
    resize_premultiplied_lanczos(&image, dst_w, dst_h)
}

fn sinc(x: f32) -> f32 {
    if x.abs() < 1e-6 {
        1.0
    } else {
        let pi_x = std::f32::consts::PI * x;
        pi_x.sin() / pi_x
    }
}

fn build_lanczos_taps(src_len: usize, dst_len: usize) -> Vec<Vec<(usize, f32)>> {
    if src_len == dst_len {
        return (0..dst_len).map(|i| vec![(i, 1.0)]).collect();
    }
    let ratio = src_len as f32 / dst_len as f32;
    let downscaling = dst_len < src_len;
    let lobes = if downscaling { 3.0 } else { 2.0 };
    let support_scale = if downscaling { ratio } else { 1.0 };
    let radius = lobes * support_scale;
    let mut table = Vec::with_capacity(dst_len);
    for dst in 0..dst_len {
        let center = (dst as f32 + 0.5) * ratio - 0.5;
        let left = (center - radius).floor().max(0.0) as usize;
        let right = (center + radius).ceil().min((src_len - 1) as f32) as usize;
        let mut taps = Vec::with_capacity(right.saturating_sub(left) + 1);
        let mut sum = 0.0f32;
        for src in left..=right {
            let x = (src as f32 - center) / support_scale;
            if x.abs() < lobes {
                let w = sinc(x) * sinc(x / lobes);
                taps.push((src, w));
                sum += w;
            }
        }
        if sum.abs() > 1e-6 {
            let inv = 1.0 / sum;
            for (_, w) in &mut taps {
                *w *= inv;
            }
        } else {
            let nearest = center.round().clamp(0.0, (src_len - 1) as f32) as usize;
            taps.clear();
            taps.push((nearest, 1.0));
        }
        table.push(taps);
    }
    table
}

fn resize_premultiplied_lanczos(image: &IconImage, dst_w: u32, dst_h: u32) -> IconImage {
    let src_w = image.width as usize;
    let src_h = image.height as usize;
    let dst_w_u = dst_w as usize;
    let dst_h_u = dst_h as usize;
    let x_taps = build_lanczos_taps(src_w, dst_w_u);
    let y_taps = build_lanczos_taps(src_h, dst_h_u);

    let mut tmp = vec![[0.0f32; 4]; dst_w_u * src_h];
    for sy in 0..src_h {
        let row_base = sy * src_w;
        let out_row = sy * dst_w_u;
        for (dx, taps) in x_taps.iter().enumerate() {
            let mut acc = [0.0f32; 4];
            for &(sx, w) in taps {
                let off = (row_base + sx) * 4;
                if off + 3 < image.rgba.len() {
                    acc[0] += f32::from(image.rgba[off]) * w;
                    acc[1] += f32::from(image.rgba[off + 1]) * w;
                    acc[2] += f32::from(image.rgba[off + 2]) * w;
                    acc[3] += f32::from(image.rgba[off + 3]) * w;
                }
            }
            tmp[out_row + dx] = acc;
        }
    }

    let mut out = vec![0u8; dst_w_u * dst_h_u * 4];
    for (dy, taps) in y_taps.iter().enumerate() {
        let out_row = dy * dst_w_u;
        for dx in 0..dst_w_u {
            let mut acc = [0.0f32; 4];
            for &(sy, w) in taps {
                let px = tmp[sy * dst_w_u + dx];
                acc[0] += px[0] * w;
                acc[1] += px[1] * w;
                acc[2] += px[2] * w;
                acc[3] += px[3] * w;
            }
            let a = acc[3].round().clamp(0.0, 255.0) as u8;
            let max_rgb = f32::from(a);
            let dst = (out_row + dx) * 4;
            out[dst] = acc[0].round().clamp(0.0, max_rgb) as u8;
            out[dst + 1] = acc[1].round().clamp(0.0, max_rgb) as u8;
            out[dst + 2] = acc[2].round().clamp(0.0, max_rgb) as u8;
            out[dst + 3] = a;
        }
    }

    IconImage {
        width: dst_w,
        height: dst_h,
        rgba: out,
    }
}

/// Downscales an oversized premultiplied-RGBA icon bitmap while preserving aspect
/// ratio so Shell providers returning 1024 px bitmaps never bloat icon caches.
fn downscale_if_oversized(image: IconImage, max_edge: u32) -> IconImage {
    let max_edge = max_edge.max(1);
    if image.width <= max_edge && image.height <= max_edge {
        return image;
    }
    resize_icon_to_fit(image, max_edge)
}

fn hbitmap_to_image(hbitmap: HBITMAP) -> Result<IconImage> {
    let mut bitmap = BITMAP::default();
    let copied = unsafe {
        GetObjectW(
            HGDIOBJ(hbitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut BITMAP as *mut c_void),
        )
    };
    if copied == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
        return Err(PlatformError::Icon(
            "GetObjectW returned an empty bitmap".to_string(),
        ));
    }
    let width = bitmap.bmWidth as u32;
    let height = bitmap.bmHeight as u32;

    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            biSizeImage: width * height * 4,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        ..Default::default()
    };
    let mut buffer = vec![0u8; (width as usize) * (height as usize) * 4];
    // A screen DC is required when the shell hands us a device dependent
    // bitmap rather than a DIB section.
    let screen_dc = unsafe { GetDC(None) };
    let scan_lines = unsafe {
        GetDIBits(
            screen_dc,
            hbitmap,
            0,
            height,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        let _ = ReleaseDC(None, screen_dc);
    }
    if scan_lines == 0 {
        return Err(PlatformError::Icon(
            "GetDIBits returned no scan lines".to_string(),
        ));
    }

    Ok(normalize_bgra_in_place(buffer, width, height))
}

/// Converts a top-down BGRA buffer into premultiplied RGBA.
///
/// The shell is inconsistent about premultiplication: some providers return
/// straight alpha, others already premultiplied. A single scan for `rgb > a`
/// tells us which one we received and avoids dark halos around icons.
#[cfg(test)]
fn normalize_bgra(bgra: &[u8], width: u32, height: u32) -> IconImage {
    normalize_bgra_in_place(bgra.to_vec(), width, height)
}

fn normalize_bgra_in_place(mut buffer: Vec<u8>, width: u32, height: u32) -> IconImage {
    let expected_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    buffer.truncate(expected_bytes);
    let (pixels, _) = buffer.as_chunks_mut::<4>();
    let mut has_alpha = false;
    let mut straight = false;
    for pixel in pixels.iter_mut() {
        let b = pixel[0];
        let r = pixel[2];
        let a = pixel[3];
        pixel[0] = r;
        pixel[2] = b;
        if a != 0 {
            has_alpha = true;
            if b > a || pixel[1] > a || r > a {
                straight = true;
            }
        }
    }
    if !has_alpha {
        for pixel in pixels.iter_mut() {
            pixel[3] = 255;
        }
    } else if straight {
        for pixel in pixels.iter_mut() {
            let alpha = u32::from(pixel[3]);
            if alpha < 255 {
                pixel[0] = ((u32::from(pixel[0]) * alpha) / 255) as u8;
                pixel[1] = ((u32::from(pixel[1]) * alpha) / 255) as u8;
                pixel[2] = ((u32::from(pixel[2]) * alpha) / 255) as u8;
            }
        }
    }

    IconImage {
        width,
        height,
        rgba: buffer,
    }
}

pub(crate) fn encode_straight_png(premultiplied_rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let row_bytes = (width as usize) * 4;
    let mut raw = Vec::with_capacity((row_bytes + 1) * (height as usize));
    for y in 0..(height as usize) {
        raw.push(0); // filter type 0 (None)
        let row_start = y * row_bytes;
        for x in 0..(width as usize) {
            let offset = row_start + x * 4;
            if offset + 3 >= premultiplied_rgba.len() {
                raw.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let r = premultiplied_rgba[offset];
            let g = premultiplied_rgba[offset + 1];
            let b = premultiplied_rgba[offset + 2];
            let a = premultiplied_rgba[offset + 3];
            match a {
                0 => raw.extend_from_slice(&[0, 0, 0, 0]),
                255 => raw.extend_from_slice(&[r, g, b, 255]),
                _ => {
                    let alpha = u16::from(a);
                    let half = alpha / 2;
                    let unpremul =
                        |c: u8| -> u8 { ((u16::from(c) * 255 + half) / alpha).min(255) as u8 };
                    raw.extend_from_slice(&[unpremul(r), unpremul(g), unpremul(b), a]);
                }
            }
        }
    }

    let mut zlib = Vec::with_capacity(raw.len() + 16);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0;
    while offset < raw.len() {
        let end = (offset + 65_535).min(raw.len());
        let block = &raw[offset..end];
        let is_last = end == raw.len();
        let len = block.len() as u16;
        zlib.push(u8::from(is_last));
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
        offset = end;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc = crc32_update(0xFFFF_FFFF, chunk_type);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &byte in bytes {
        s1 = (s1 + u32::from(byte)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn encode_base64_into(bytes: &[u8], out: &mut String) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_alpha_is_premultiplied() {
        let bgra = [0u8, 0, 255, 128];
        let image = normalize_bgra(&bgra, 1, 1);
        assert_eq!(image.rgba, vec![128, 0, 0, 128]);
    }

    #[test]
    fn premultiplied_alpha_is_preserved() {
        let bgra = [0u8, 0, 100, 128];
        let image = normalize_bgra(&bgra, 1, 1);
        assert_eq!(image.rgba, vec![100, 0, 0, 128]);
    }

    #[test]
    fn missing_alpha_becomes_opaque() {
        let bgra = [10u8, 20, 30, 0];
        let image = normalize_bgra(&bgra, 1, 1);
        assert_eq!(image.rgba, vec![30, 20, 10, 255]);
    }

    #[test]
    fn wic_decodes_and_scales_png_to_premultiplied_rgba() {
        let _com = ComGuard::sta();
        let dir = crate::test_data_dir().join(format!("wic-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let png_path = dir.join("sample.png");
        // Premultiplied semi-transparent red 64x64 image -> straight PNG -> WIC back to premultiplied.
        let mut rgba = vec![0u8; 64 * 64 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[128, 0, 0, 128]);
        }
        let png_bytes = encode_straight_png(&rgba, 64, 64);
        std::fs::write(&png_path, png_bytes).expect("write png");

        let native = decode_image_file(&png_path, 96).expect("decode native");
        assert_eq!((native.width, native.height), (64, 64));
        assert!((i32::from(native.rgba[0]) - 128).abs() <= 2);
        assert_eq!(native.rgba[3], 128);

        let scaled = decode_image_file(&png_path, 32).expect("decode scaled");
        assert_eq!((scaled.width, scaled.height), (32, 32));
        assert_eq!(scaled.rgba[3], 128);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[ignore]
    #[test]
    fn diag_folder_icon_pixels() {
        let _com = ComGuard::sta();

        // 1. Check packaged Store apps pixel parity between default and SIIGBF_ICONONLY
        if let Ok(apps) = crate::store::scan_store_apps() {
            let mut size_diffs = 0usize;
            let mut pixel_diffs = 0usize;
            for app in &apps {
                let path = format!("shell:AppsFolder\\{}", app.aumid);
                let wide_path = wide(&path);
                let Ok(item) = (unsafe {
                    SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(
                        PCWSTR::from_raw(wide_path.as_ptr()),
                        None::<&IBindCtx>,
                    )
                }) else {
                    continue;
                };
                let Ok(hb_def) = (unsafe {
                    item.GetImage(
                        SIZE { cx: 128, cy: 128 },
                        SIIGBF(SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0),
                    )
                }) else {
                    continue;
                };
                let Ok(hb_ico) = (unsafe {
                    item.GetImage(
                        SIZE { cx: 128, cy: 128 },
                        SIIGBF(SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0 | SIIGBF_ICONONLY.0),
                    )
                }) else {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(hb_def.0));
                    }
                    eprintln!("STORE ICONONLY FAILED: {}", app.display_name);
                    continue;
                };
                let img_def = hbitmap_to_image(hb_def).unwrap();
                let img_ico = hbitmap_to_image(hb_ico).unwrap();
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(hb_def.0));
                    let _ = DeleteObject(HGDIOBJ(hb_ico.0));
                }
                if (img_def.width, img_def.height) != (img_ico.width, img_ico.height) {
                    size_diffs += 1;
                    eprintln!(
                        "STORE SIZE DIFF {}: def={}x{} ico={}x{}",
                        app.display_name,
                        img_def.width,
                        img_def.height,
                        img_ico.width,
                        img_ico.height
                    );
                } else if img_def.rgba != img_ico.rgba {
                    pixel_diffs += 1;
                    let def_nza = img_def
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| p[3] != 0)
                        .count();
                    let ico_nza = img_ico
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| p[3] != 0)
                        .count();
                    eprintln!(
                        "STORE PIXEL DIFF {}: {}x{} def_nza={def_nza} ico_nza={ico_nza}",
                        app.display_name, img_def.width, img_def.height
                    );
                }
            }
            eprintln!(
                "Checked {} store apps: size_diffs={size_diffs} pixel_diffs={pixel_diffs}",
                apps.len()
            );
        }

        // 2. Check why assets paths failed earlier and check trailing backslash on folders
        for path in [
            "D:\\Project",
            "D:\\Project\\",
            "D:\\",
            "C:\\Windows\\System32\\imageres.dll",
            "D:\\Project\\Glide-Dock\\assets\\logo.png",
        ] {
            let wide_path = wide(path);
            let res: windows::core::Result<IShellItemImageFactory> = unsafe {
                SHCreateItemFromParsingName(PCWSTR::from_raw(wide_path.as_ptr()), None::<&IBindCtx>)
            };
            match res {
                Ok(item) => {
                    for (mode, extra) in [("default", 0), ("icon_only", SIIGBF_ICONONLY.0)] {
                        let flags = SIIGBF(SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0 | extra);
                        if let Ok(hb) = unsafe { item.GetImage(SIZE { cx: 128, cy: 128 }, flags) } {
                            let img = hbitmap_to_image(hb).unwrap();
                            unsafe {
                                let _ = DeleteObject(HGDIOBJ(hb.0));
                            }
                            let nz_a = img
                                .rgba
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .filter(|p| p[3] != 0)
                                .count();
                            let tl = &img.rgba[0..4];
                            eprintln!(
                                "{path} [{mode}]: {}x{} nz_a={nz_a}/{} tl={tl:?}",
                                img.width,
                                img.height,
                                img.width * img.height
                            );
                        }
                    }
                }
                Err(e) => eprintln!("{path}: ERR {e}"),
            }
        }

        // 3. extract_icon must force ICONONLY for directories so folder icons
        // stay transparent instead of rendering on an opaque black tile.
        for path in ["D:\\Project\\", "D:\\Project"] {
            let img = extract_icon(path, 128).unwrap();
            let tl = &img.rgba[0..4];
            eprintln!(
                "extract_icon({path}): {}x{} tl={tl:?}",
                img.width, img.height
            );
            assert_eq!(tl[3], 0, "corner of folder icon must be transparent");
        }
    }

    #[test]
    fn extracts_system_icon() {
        let icon = extract_icon("C:\\Windows\\System32\\notepad.exe", 64);
        if let Ok(icon) = icon {
            assert!(icon.width > 0);
            assert_eq!(
                icon.rgba.len(),
                icon.width as usize * icon.height as usize * 4
            );
            assert!(icon.rgba.iter().any(|value| *value > 0));
        }
    }

    #[test]
    fn extracts_packaged_app_icon() {
        let _com = ComGuard::sta();
        let Ok(apps) = crate::store::scan_store_apps() else {
            return;
        };
        let Some(app) = apps.first() else {
            return;
        };
        let path = format!("shell:AppsFolder\\{}", app.aumid);
        let icon = extract_icon(&path, 64).expect("packaged icon");
        assert!(icon.width > 0);
        assert!(icon.rgba.iter().any(|value| *value > 0));
    }

    #[test]
    fn extracts_indexed_icon_and_honours_the_index() {
        let _com = ComGuard::sta();
        let container = "C:\\Windows\\System32\\shell32.dll";
        if !Path::new(container).is_file() {
            return;
        }
        let first = extract_icon(&format!("{container},0"), 64).expect("icon index 0");
        let second = extract_icon(&format!("{container},1"), 64).expect("icon index 1");
        assert!(first.width > 0 && second.width > 0);
        assert!(first.rgba.iter().any(|value| *value > 0));
        assert_ne!(
            first.rgba, second.rgba,
            "the resource index must select a different icon"
        );
    }

    #[test]
    fn extracts_shell_namespace_icon_with_transparency() {
        let _com = ComGuard::sta();
        let items = crate::system_items::known_system_items();
        let Some(item) = items.first() else {
            return;
        };
        let icon = extract_icon(&item.parsing_name, 64).expect("namespace icon");
        assert!(icon.width > 0);
        assert!(icon.rgba.iter().any(|value| *value > 0));
        assert!(
            icon.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] < 255),
            "SIIGBF_ICONONLY must yield a transparent icon, not an opaque thumbnail tile"
        );
    }

    #[test]
    fn encodes_png_data_url_with_valid_signature() {
        let image = IconImage {
            width: 2,
            height: 1,
            rgba: vec![128, 0, 0, 128, 0, 255, 0, 255],
        };
        let url = image.to_png_data_url();
        assert!(url.starts_with("data:image/png;base64,iVBORw0KGgo"));
        assert_eq!(url.len() % 4, "data:image/png;base64,".len() % 4);
    }

    #[test]
    fn process_request_skips_com_on_cache_hit_and_populates_on_miss() {
        let dir = crate::test_data_dir().join(format!("icons-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = IconCache::new(dir.clone());
        let cached_image = IconImage {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
        };
        let virtual_path = "shell:AppsFolder\\CacheTest.App_1!App".to_string();
        let req = IconRequest {
            item_id: 7,
            paths: vec![virtual_path],
            size: 96,
            generation: 1,
            force: false,
        };
        cache.save(&req.paths, req.size, &cached_image);

        let mut com = None;
        let (result, used_com) = process_request(&req, Some(&cache), &mut com);
        assert!(!used_com);
        assert!(com.is_none());
        assert_eq!(result.image.as_ref(), Some(&cached_image));

        let real_exe = "C:\\Windows\\System32\\notepad.exe";
        if std::path::Path::new(real_exe).exists() {
            let miss_req = IconRequest {
                item_id: 8,
                paths: vec![real_exe.to_string()],
                size: 64,
                generation: 1,
                force: false,
            };
            let (miss_res, miss_used_com) = process_request(&miss_req, Some(&cache), &mut com);
            assert!(miss_used_com);
            assert!(com.is_some());
            if let Some(extracted) = miss_res.image {
                assert_eq!(cache.load(&miss_req.paths, 64), Some(extracted));
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn force_request_re_extracts_despite_a_warm_virtual_cache() {
        let dir = crate::test_data_dir().join(format!("icons-force-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = IconCache::new(dir.clone());
        let stale = IconImage {
            width: 2,
            height: 2,
            rgba: vec![1; 16],
        };
        let paths = vec!["shell:::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()];
        cache.save(&paths, 64, &stale);

        let mut com = None;
        let warm = IconRequest {
            item_id: 1,
            paths,
            size: 64,
            generation: 1,
            force: false,
        };
        let (warm_result, warm_com) = process_request(&warm, Some(&cache), &mut com);
        assert!(!warm_com, "a normal request is served from the cache");
        assert_eq!(warm_result.image, Some(stale.clone()));

        let forced = IconRequest {
            force: true,
            ..warm
        };
        let (forced_result, forced_com) = process_request(&forced, Some(&cache), &mut com);
        assert!(
            forced_com,
            "a forced request must re-extract, not reuse the TTL entry"
        );
        assert_ne!(forced_result.image, Some(stale));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn viewport_resumes_after_backpressure_and_retries_a_failed_wake() {
        let mut queue = IconQueueState::new();
        let count = MAX_ICON_QUEUE as u32 + 50;
        let mut requests = (0..count).map(|id| (id, vec![id.to_string(), "fallback".into()]));
        queue.fill_viewport(&mut requests, 64, true);
        let mut received = Vec::new();
        while !queue.pending.is_empty() {
            while let Some(request) = queue.begin_next() {
                finish_empty(&mut queue, request);
            }
            assert!(queue.ready.len() <= MAX_READY_ICONS);
            if !queue.pending.is_empty() {
                assert_eq!(queue.ready.len(), MAX_READY_ICONS);
            }
            assert!(!queue.notify_if_needed(|| false));
            assert!(queue.notify_if_needed(|| true));
            assert!(queue.notify_if_needed(|| panic!("duplicate wake")));
            for (result, source) in queue.drain() {
                assert_eq!(source, Some(result.item_id.to_string()));
                received.push(result.item_id);
            }
            queue.fill_viewport(&mut requests, 64, false);
            assert!(queue.pending.len() <= MAX_ICON_QUEUE);
        }
        assert_eq!(received, (0..count).collect::<Vec<_>>());
    }

    fn finish_empty(queue: &mut IconQueueState, request: IconRequest) {
        let result = IconResult {
            item_id: request.item_id,
            generation: request.generation,
            image: None,
            error: None,
        };
        queue.complete(result, request.paths);
    }

    #[test]
    fn scrolling_preserves_forced_jobs_and_skips_ready_or_busy_icons() {
        let mut queue = IconQueueState::new();
        let jobs = |id| (id, vec![format!("p{id}")]);
        queue.fill_viewport(&mut (1..=4).map(jobs), 96, true);
        let first = queue.begin_next().unwrap();
        finish_empty(&mut queue, first);
        let busy = queue.begin_next().unwrap();
        queue.push(IconRequest {
            item_id: 3,
            paths: vec!["bin".into()],
            size: 96,
            generation: 0,
            force: true,
        });
        queue.fill_viewport(&mut [1, 2, 3, 5].into_iter().map(jobs), 96, true);
        assert_eq!(queue.pending.len(), 2);
        assert!(queue.pending[0].force);
        assert_eq!(queue.pending[0].item_id, 3);
        assert_eq!(queue.pending[1].item_id, 5);
        queue.cancel(2);
        finish_empty(&mut queue, busy);
        assert_eq!(queue.ready.len(), 1);
        let late = queue.begin_next().unwrap();
        queue.set_generation(1);
        finish_empty(&mut queue, late);
        assert!(queue.drain().is_empty());
        assert!(queue.pending.is_empty());
    }

    #[test]
    fn queue_coalesces_cancels_drops_stale_generations_and_bounds_size() {
        let mut q = IconQueueState::new();
        q.set_generation(2);
        q.push(IconRequest {
            item_id: 1,
            paths: vec!["old".into()],
            size: 64,
            generation: 1,
            force: false,
        });
        assert!(q.pending.is_empty());

        q.push(IconRequest {
            item_id: 5,
            paths: vec!["a".into()],
            size: 64,
            generation: 2,
            force: true,
        });
        q.push(IconRequest {
            item_id: 5,
            paths: vec!["b".into()],
            size: 96,
            generation: 2,
            force: false,
        });
        assert_eq!(q.pending.len(), 1);
        assert_eq!(q.pending[0].size, 96);
        assert!(q.pending[0].force);

        q.cancel(5);
        assert!(q.pending.is_empty());

        for id in 0..(MAX_ICON_QUEUE as u32 + 40) {
            q.push(IconRequest {
                item_id: id,
                paths: vec![format!("p{id}")],
                size: 64,
                generation: 2,
                force: false,
            });
        }
        assert_eq!(q.pending.len(), MAX_ICON_QUEUE);

        q.set_generation(3);
        assert!(q.pending.is_empty());
    }

    #[test]
    fn downscale_shrinks_oversized_icons_preserving_aspect() {
        let src = IconImage {
            width: 512,
            height: 256,
            rgba: vec![200; 512 * 256 * 4],
        };
        let scaled = downscale_if_oversized(src, 128);
        assert_eq!((scaled.width, scaled.height), (128, 64));
        assert_eq!(scaled.rgba.len(), 128 * 64 * 4);
        assert!(scaled.rgba.iter().all(|&b| b == 200));

        let small = IconImage {
            width: 64,
            height: 64,
            rgba: vec![42; 64 * 64 * 4],
        };
        let untouched = downscale_if_oversized(small.clone(), 128);
        assert_eq!(untouched, small);
    }

    fn assert_premultiplied_valid(image: &IconImage) {
        for px in image.rgba.as_chunks::<4>().0 {
            assert!(
                px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3],
                "invalid premultiplied pixel {px:?}"
            );
        }
    }

    #[test]
    fn resize_icon_to_fit_downscales_and_upscales_exact_edge_with_valid_premultiplied_alpha() {
        // Constant color preservation on downscale and aspect preservation.
        let src_sq = IconImage {
            width: 256,
            height: 256,
            rgba: vec![180; 256 * 256 * 4],
        };
        let down_sq = resize_icon_to_fit(src_sq, 40);
        assert_eq!((down_sq.width, down_sq.height), (40, 40));
        assert!(down_sq.rgba.iter().all(|&b| b == 180));
        assert_premultiplied_valid(&down_sq);

        let src_wide = IconImage {
            width: 256,
            height: 128,
            rgba: vec![120; 256 * 128 * 4],
        };
        let down_wide = resize_icon_to_fit(src_wide, 40);
        assert_eq!((down_wide.width, down_wide.height), (40, 20));
        assert_premultiplied_valid(&down_wide);

        // Upscaling a smaller icon reaches the exact target edge and produces smooth edges.
        let mut small_rgba = vec![0u8; 32 * 32 * 4];
        for y in 0..32usize {
            for x in 0..32usize {
                if (x as f32 - 15.5).hypot(y as f32 - 15.5) <= 10.0 {
                    let off = (y * 32 + x) * 4;
                    small_rgba[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        let up = resize_icon_to_fit(
            IconImage {
                width: 32,
                height: 32,
                rgba: small_rgba,
            },
            40,
        );
        assert_eq!((up.width, up.height), (40, 40));
        assert_premultiplied_valid(&up);
        assert!(
            up.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[3] > 0 && px[3] < 255),
            "upscaled circle edge should retain anti-aliased alpha"
        );

        // Exact-size image stays exact size while clamping invalid premultiplied RGB > A.
        let clamped = resize_icon_to_fit(
            IconImage {
                width: 64,
                height: 64,
                rgba: [255u8, 200, 100, 128].repeat(64 * 64),
            },
            64,
        );
        assert_eq!((clamped.width, clamped.height), (64, 64));
        assert_eq!(&clamped.rgba[0..4], &[128, 128, 100, 128]);
    }

    #[test]
    fn decode_image_file_premultiplies_before_scaling_without_dark_halo() {
        let _com = ComGuard::sta();
        let dir = crate::test_data_dir().join(format!("wic-halo-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let png_path = dir.join("half_white.png");

        // Half transparent black, half opaque white.
        let mut rgba = vec![0u8; 64 * 64 * 4];
        for y in 0..64usize {
            for x in 32..64usize {
                let off = (y * 64 + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let png_bytes = encode_straight_png(&rgba, 64, 64);
        std::fs::write(&png_path, png_bytes).expect("write png");

        for (img, expected) in [
            (decode_image_file(&png_path, 32).expect("decode 32"), 32),
            (
                extract_icon_thumbnail(&png_path.to_string_lossy(), 40).expect("thumb 40"),
                40,
            ),
        ] {
            assert_eq!(img.width.max(img.height), expected);
            assert_premultiplied_valid(&img);
            let mut saw_boundary = false;
            for px in img.rgba.as_chunks::<4>().0 {
                if px[3] > 8 && px[3] < 247 {
                    saw_boundary = true;
                    for c in 0..3 {
                        assert!(
                            (i32::from(px[c]) - i32::from(px[3])).abs() <= 2,
                            "dark halo detected in boundary pixel {px:?}"
                        );
                    }
                }
            }
            assert!(saw_boundary, "expected semi-transparent boundary pixels");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_icon_thumbnail_returns_exact_target_edge() {
        let _com = ComGuard::sta();
        let candidates = [
            "C:\\Windows\\System32\\notepad.exe",
            "C:\\Windows\\System32\\shell32.dll,0",
        ];
        for path in candidates {
            let file = path.split(',').next().unwrap_or(path);
            if !Path::new(file).is_file() {
                continue;
            }
            for target in [40u32, 45u32] {
                let img = extract_icon_thumbnail(path, target).expect("extract thumbnail");
                assert_eq!(
                    img.width.max(img.height),
                    target,
                    "path={path} target={target}"
                );
                assert_premultiplied_valid(&img);
            }
        }
    }
}
