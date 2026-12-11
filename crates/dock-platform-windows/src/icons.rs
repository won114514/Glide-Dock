//! Icon extraction on a dedicated STA thread.
//!
//! Shell calls can block for hundreds of milliseconds (network paths, damaged
//! shortcuts). The UI thread only submits requests and receives results through
//! an `mpsc` channel plus a posted `WM_ICON_READY` message.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{CoFreeUnusedLibrariesEx, IBindCtx};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_BIGGERSIZEOK,
    SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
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
    /// Path that produced the image.
    pub source: Option<String>,
    /// Failure description.
    pub error: Option<String>,
}

/// Handle to the icon worker thread.
pub struct IconService {
    sender: Sender<IconRequest>,
    receiver: Receiver<IconResult>,
    current_generation: Arc<AtomicU64>,
}

impl IconService {
    /// Spawns the worker without disk caching. `hwnd` is used to wake the UI thread.
    #[must_use]
    pub fn spawn(hwnd: HWND) -> Self {
        Self::with_cache_dir(hwnd, None)
    }

    /// Spawns the worker backed by an optional disk cache directory.
    #[must_use]
    pub fn with_cache_dir(hwnd: HWND, cache_dir: Option<PathBuf>) -> Self {
        let (request_sender, request_receiver) = mpsc::channel::<IconRequest>();
        let (result_sender, result_receiver) = mpsc::channel::<IconResult>();
        let current_generation = Arc::new(AtomicU64::new(0));
        let worker_generation = Arc::clone(&current_generation);
        let hwnd_value = hwnd.0 as isize;
        let spawn_result = thread::Builder::new()
            .name("glide-dock-icons".to_string())
            .spawn(move || {
                let cache = cache_dir.map(IconCache::new);
                let mut com: Option<ComGuard> = None;
                let mut loaded_from_com = false;
                loop {
                    let next = if loaded_from_com {
                        match request_receiver.recv_timeout(Duration::from_secs(2)) {
                            Ok(req) => Some(req),
                            Err(RecvTimeoutError::Timeout) => {
                                unsafe {
                                    CoFreeUnusedLibrariesEx(0, Some(0));
                                }
                                loaded_from_com = false;
                                continue;
                            }
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match request_receiver.recv() {
                            Ok(req) => Some(req),
                            Err(_) => break,
                        }
                    };
                    let Some(request) = next else {
                        continue;
                    };
                    if request.generation < worker_generation.load(Ordering::Acquire) {
                        continue;
                    }
                    let (result, used_com) = process_request(&request, cache.as_ref(), &mut com);
                    if used_com {
                        loaded_from_com = true;
                    }
                    let _ = result_sender.send(result);
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_value as *mut c_void)),
                            WM_ICON_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
        if let Err(error) = spawn_result {
            tracing::error!(%error, "failed to spawn icon worker");
        }
        Self {
            sender: request_sender,
            receiver: result_receiver,
            current_generation,
        }
    }

    /// Updates the active configuration generation so queued stale requests can
    /// be skipped by the worker before invoking Shell icon extraction.
    pub fn set_generation(&self, generation: u64) {
        self.current_generation.store(generation, Ordering::Release);
    }

    /// Queues an icon extraction. Failures are silently ignored when the worker
    /// has already exited; the renderer falls back to placeholder tiles.
    pub fn request(&self, item_id: u32, paths: Vec<String>, size: u32, generation: u64) {
        let _ = self.sender.send(IconRequest {
            item_id,
            paths,
            size,
            generation,
        });
    }

    /// Drains all completed results.
    #[must_use]
    pub fn drain(&self) -> Vec<IconResult> {
        self.receiver.try_iter().collect()
    }
}

fn process_request(
    request: &IconRequest,
    cache: Option<&IconCache>,
    com: &mut Option<ComGuard>,
) -> (IconResult, bool) {
    if let Some(cache) = cache
        && let Some(image) = cache.load(&request.paths, request.size)
    {
        return (
            IconResult {
                item_id: request.item_id,
                generation: request.generation,
                image: Some(image),
                source: request.paths.iter().find(|p| !p.trim().is_empty()).cloned(),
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
                        source: Some(path.clone()),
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
            source: None,
            error: Some("no candidate path produced an icon".to_string()),
        },
        true,
    )
}

/// Extracts a single icon through `IShellItemImageFactory`.
pub fn extract_icon(path: &str, size: u32) -> Result<IconImage> {
    let wide_path = wide(path);
    let item: IShellItemImageFactory = unsafe {
        SHCreateItemFromParsingName(PCWSTR::from_raw(wide_path.as_ptr()), None::<&IBindCtx>)
    }
    .map_err(|error| PlatformError::com(&error))?;

    let flags = SIIGBF(SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0);
    let hbitmap = unsafe {
        item.GetImage(
            SIZE {
                cx: size as i32,
                cy: size as i32,
            },
            flags,
        )
    }
    .map_err(|error| PlatformError::icon(&error))?;

    let image = hbitmap_to_image(hbitmap);
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));
    }
    image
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

fn encode_straight_png(premultiplied_rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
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

    #[ignore]
    #[test]
    fn diag_folder_icon_pixels() {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::UI::Shell::{IPersistFile, IShellLinkW};

        let _com = ComGuard::sta();
        let test_dir = crate::test_data_dir().join("diag_folder");
        let empty_dir = test_dir.join("empty");
        let nonempty_dir = test_dir.join("nonempty");
        let nested_dir = test_dir.join("nested");
        let _ = std::fs::create_dir_all(&empty_dir);
        let _ = std::fs::create_dir_all(&nonempty_dir);
        let _ = std::fs::create_dir_all(nested_dir.join("sub"));
        let _ = std::fs::write(nonempty_dir.join("sample.txt"), b"hello");
        // Write a tiny valid 1x1 PNG in nested_dir
        let tiny_png = encode_straight_png(&[255, 0, 0, 255], 1, 1);
        let _ = std::fs::write(nested_dir.join("img.png"), &tiny_png);

        let lnk_path = test_dir.join("folder.lnk");
        if let Ok(link) = unsafe {
            CoCreateInstance::<_, IShellLinkW>(
                &windows::Win32::UI::Shell::ShellLink,
                None,
                CLSCTX_INPROC_SERVER,
            )
        } {
            let target_w = wide(nonempty_dir.to_string_lossy().as_ref());
            let lnk_w = wide(lnk_path.to_string_lossy().as_ref());
            unsafe {
                let _ = link.SetPath(PCWSTR::from_raw(target_w.as_ptr()));
                if let Ok(file) = link.cast::<IPersistFile>() {
                    let _ = file.Save(PCWSTR::from_raw(lnk_w.as_ptr()), true);
                }
            }
        }

        let paths = [
            "D:\\Project\\Glide-Dock".to_string(),
            "D:\\Project".to_string(),
            "D:\\Project\\fonts".to_string(),
            "C:\\Windows".to_string(),
            empty_dir.to_string_lossy().into_owned(),
            nonempty_dir.to_string_lossy().into_owned(),
            nested_dir.to_string_lossy().into_owned(),
            lnk_path.to_string_lossy().into_owned(),
        ];

        for path in &paths {
            for size in [64i32, 96, 128, 256] {
                for icon_only in [false, true] {
                    let wide_path = wide(path);
                    let item: IShellItemImageFactory = match unsafe {
                        SHCreateItemFromParsingName(
                            PCWSTR::from_raw(wide_path.as_ptr()),
                            None::<&IBindCtx>,
                        )
                    } {
                        Ok(item) => item,
                        Err(e) => {
                            eprintln!("{path}: SHCreateItemFromParsingName ERR {e}");
                            continue;
                        }
                    };
                    let mut raw_flags = SIIGBF_RESIZETOFIT.0 | SIIGBF_BIGGERSIZEOK.0;
                    if icon_only {
                        raw_flags |= SIIGBF_ICONONLY.0;
                    }
                    let hbitmap = match unsafe {
                        item.GetImage(SIZE { cx: size, cy: size }, SIIGBF(raw_flags))
                    } {
                        Ok(hb) => hb,
                        Err(e) => {
                            eprintln!("{path} size={size} icon_only={icon_only}: ERR {e}");
                            continue;
                        }
                    };
                    let mut bitmap = BITMAP::default();
                    unsafe {
                        GetObjectW(
                            HGDIOBJ(hbitmap.0),
                            std::mem::size_of::<BITMAP>() as i32,
                            Some(&mut bitmap as *mut BITMAP as *mut c_void),
                        );
                    }
                    let w = bitmap.bmWidth as u32;
                    let h = bitmap.bmHeight as u32;
                    let mut info = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: w as i32,
                            biHeight: -(h as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: 0,
                            biSizeImage: w * h * 4,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let mut buf = vec![0u8; (w * h * 4) as usize];
                    let dc = unsafe { GetDC(None) };
                    unsafe {
                        GetDIBits(
                            dc,
                            hbitmap,
                            0,
                            h,
                            Some(buf.as_mut_ptr().cast()),
                            &mut info,
                            DIB_RGB_COLORS,
                        );
                        let _ = ReleaseDC(None, dc);
                        let _ = DeleteObject(HGDIOBJ(hbitmap.0));
                    }
                    let non_zero_alpha = buf.chunks_exact(4).filter(|p| p[3] != 0).count();
                    let opaque_black = buf
                        .chunks_exact(4)
                        .filter(|p| p == &[0, 0, 0, 255])
                        .count();
                    let invalid_premul = buf
                        .chunks_exact(4)
                        .filter(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3])
                        .count();
                    let zero_a_nonzero_rgb = buf
                        .chunks_exact(4)
                        .filter(|p| p[3] == 0 && (p[0] != 0 || p[1] != 0 || p[2] != 0))
                        .count();
                    let corner = &buf[0..4];
                    let corner_br = &buf[buf.len() - 4..];
                    eprintln!(
                        "{path} size={size} icon_only={icon_only}: {w}x{h} bpp={} nz_a={non_zero_alpha}/{} op_blk={opaque_black} gt_a={invalid_premul} a0_rgb={zero_a_nonzero_rgb} tl={corner:?} br={corner_br:?}",
                        bitmap.bmBitsPixel,
                        w * h
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(&test_dir);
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
            paths: vec![virtual_path.clone()],
            size: 96,
            generation: 1,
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
}
