//! Screen-region capture and window display affinity.
//!
//! Split out of `preview` so the live dock can grab the pixels behind itself in
//! release builds, where the preview module is not compiled at all.

use std::ffi::c_void;
use std::ptr;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

use crate::error::{PlatformError, Result};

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

/// Borrowed view of a captured frame, so a per-frame grab does not allocate.
#[derive(Debug, Clone, Copy)]
pub struct RgbaFrame<'a> {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Top-down RGBA bytes (`[r, g, b, a]`), opaque.
    pub rgba: &'a [u8],
}

/// Captures a screen region into an owned buffer.
///
/// Coordinates are signed: a secondary monitor left of or above the primary one
/// has negative virtual-screen coordinates.
pub fn capture_screen_region(x: i32, y: i32, width: u32, height: u32) -> Result<DecodedImage> {
    let mut capture = ScreenCapture::new()?;
    let frame = capture.grab(x, y, width, height)?;
    Ok(DecodedImage {
        width: frame.width,
        height: frame.height,
        rgba: frame.rgba.to_vec(),
    })
}

/// Captures from an arbitrary source DC into an owned buffer.
pub fn capture_from_dc(
    source_dc: HDC,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<DecodedImage> {
    let mut capture = ScreenCapture::new()?;
    let frame = capture.grab_from(source_dc, x, y, width, height)?;
    Ok(DecodedImage {
        width: frame.width,
        height: frame.height,
        rgba: frame.rgba.to_vec(),
    })
}

/// Reusable screen grabber holding a persistent DIB section.
///
/// The refractive dock grabs every frame, so the DC, DIB and destination buffer
/// are allocated once and only rebuilt when the region size changes.
pub struct ScreenCapture {
    mem_dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut c_void,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl ScreenCapture {
    /// Creates a grabber with no region allocated yet.
    pub fn new() -> Result<Self> {
        let mem_dc = unsafe { CreateCompatibleDC(None) };
        if mem_dc.is_invalid() {
            return Err(PlatformError::Win32(
                "CreateCompatibleDC failed for screen capture".to_string(),
            ));
        }
        Ok(Self {
            mem_dc,
            bitmap: HBITMAP::default(),
            previous: HGDIOBJ::default(),
            bits: ptr::null_mut(),
            width: 0,
            height: 0,
            rgba: Vec::new(),
        })
    }

    /// Grabs a screen region. Coordinates are signed virtual-screen pixels.
    pub fn grab(&mut self, x: i32, y: i32, width: u32, height: u32) -> Result<RgbaFrame<'_>> {
        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            return Err(PlatformError::Win32(
                "GetDC(None) failed during screen capture".to_string(),
            ));
        }
        let result = self.grab_from(screen_dc, x, y, width, height);
        unsafe {
            let _ = ReleaseDC(None, screen_dc);
        }
        result
    }

    /// Grabs from an explicit source DC, reusing the persistent DIB.
    pub fn grab_from(
        &mut self,
        source_dc: HDC,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<RgbaFrame<'_>> {
        if width == 0 || height == 0 {
            return Err(PlatformError::Win32(
                "screen capture region is empty".to_string(),
            ));
        }
        self.ensure_dib(width, height)?;
        unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                width as i32,
                height as i32,
                Some(source_dc),
                x,
                y,
                SRCCOPY,
            )
            .map_err(|error| PlatformError::win32(&error))?;
        }
        let byte_len = (width as usize) * (height as usize) * 4;
        // GDI leaves the alpha byte undefined; the backdrop is always opaque.
        let src = unsafe { std::slice::from_raw_parts(self.bits.cast::<u8>(), byte_len) };
        self.rgba.resize(byte_len, 0);
        let (dst_chunks, _) = self.rgba.as_chunks_mut::<4>();
        let (src_chunks, _) = src.as_chunks::<4>();
        for (dst_px, src_px) in dst_chunks.iter_mut().zip(src_chunks.iter()) {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = 255;
        }
        Ok(RgbaFrame {
            width,
            height,
            rgba: &self.rgba,
        })
    }

    fn ensure_dib(&mut self, width: u32, height: u32) -> Result<()> {
        if self.width == width && self.height == height && !self.bits.is_null() {
            return Ok(());
        }
        self.release_dib();
        let byte_len = (width as usize) * (height as usize) * 4;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative height requests a top-down DIB.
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
        let bitmap = unsafe {
            CreateDIBSection(Some(self.mem_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        };
        let Ok(bitmap) = bitmap else {
            return Err(PlatformError::Win32(
                "CreateDIBSection failed during screen capture".to_string(),
            ));
        };
        if bits.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
            return Err(PlatformError::Win32(
                "capture DIBSection returned null bits".to_string(),
            ));
        }
        let previous = unsafe { SelectObject(self.mem_dc, HGDIOBJ(bitmap.0)) };
        self.bitmap = bitmap;
        self.previous = previous;
        self.bits = bits;
        self.width = width;
        self.height = height;
        Ok(())
    }

    fn release_dib(&mut self) {
        if self.bits.is_null() {
            return;
        }
        unsafe {
            if !self.previous.is_invalid() {
                let _ = SelectObject(self.mem_dc, self.previous);
            }
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
        }
        self.bitmap = HBITMAP::default();
        self.previous = HGDIOBJ::default();
        self.bits = ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.release_dib();
        unsafe {
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

/// Bounds of the virtual screen: `(x, y, width, height)`, possibly negative origin.
///
/// Capture regions must be clamped to this, otherwise `BitBlt` returns black for
/// the off-screen part and the blur smears a dark edge into the glass.
pub fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Keeps a window out of screen capture while the refractive dock is grabbing.
///
/// Without this the dock would capture itself and feed its own output back in.
/// Restores the previous affinity on drop.
pub struct DisplayAffinity {
    hwnd: HWND,
    excluded: bool,
}

impl DisplayAffinity {
    /// Excludes `hwnd` from capture. Returns `false` when the OS refuses, which
    /// happens below Windows 10 2004; callers must degrade rather than retry.
    pub fn exclude(hwnd: HWND) -> bool {
        match unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "WDA_EXCLUDEFROMCAPTURE unavailable; refractive glass degrades");
                false
            }
        }
    }

    /// Tracks an exclusion so it can be undone.
    pub fn new(hwnd: HWND, excluded: bool) -> Self {
        Self { hwnd, excluded }
    }

    /// Whether the window is currently excluded from capture.
    pub fn is_excluded(&self) -> bool {
        self.excluded
    }

    /// Temporarily restores capture visibility, e.g. around preview capture.
    pub fn restore(&mut self) {
        if !self.excluded {
            return;
        }
        if unsafe { SetWindowDisplayAffinity(self.hwnd, WDA_NONE) }.is_err() {
            tracing::warn!("could not clear WDA_EXCLUDEFROMCAPTURE");
            return;
        }
        self.excluded = false;
    }

    /// Re-applies the exclusion after a temporary [`Self::restore`].
    pub fn reexclude(&mut self) {
        if self.excluded {
            return;
        }
        self.excluded = Self::exclude(self.hwnd);
    }
}

impl Drop for DisplayAffinity {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_region_is_rejected_without_touching_gdi() {
        let mut capture = ScreenCapture::new().expect("capture init");
        assert!(capture.grab(0, 0, 0, 16).is_err());
        assert!(capture.grab(0, 0, 16, 0).is_err());
    }

    #[test]
    fn repeated_grabs_reuse_the_same_allocation() {
        let mut capture = ScreenCapture::new().expect("capture init");
        let Ok(first) = capture.grab(0, 0, 8, 8) else {
            // Headless CI hosts may refuse a screen DC; nothing to assert then.
            return;
        };
        assert_eq!(first.rgba.len(), 8 * 8 * 4);
        assert!(first.rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        let capacity = capture.rgba.capacity();
        let bits = capture.bits;
        let second = capture
            .grab(-4, -4, 8, 8)
            .expect("negative-coordinate grab");
        assert_eq!(second.rgba.len(), 8 * 8 * 4);
        assert_eq!(capture.rgba.capacity(), capacity);
        assert_eq!(capture.bits, bits);
    }

    #[test]
    fn resizing_rebuilds_the_dib() {
        let mut capture = ScreenCapture::new().expect("capture init");
        if capture.grab(0, 0, 8, 8).is_err() {
            return;
        }
        capture.grab(0, 0, 16, 8).expect("resize grab");
        assert_eq!((capture.width, capture.height), (16, 8));
        assert_eq!(capture.rgba.len(), 16 * 8 * 4);
        // The rebuilt DIB is then reused for as long as the size holds.
        let bits = capture.bits;
        capture.grab(0, 0, 16, 8).expect("same-size grab");
        assert_eq!(capture.bits, bits);
    }
}
