//! One local sample of the composited Snap target. DWM thumbnails of individual
//! windows cannot include the Shell preview. Never change window display affinity.
use crate::WorkArea;
use std::{cell::Cell, ffi::c_void, sync::Mutex};
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::{Gdi::HRGN, Imaging::GUID_WICPixelFormat32bppRGBA},
        UI::{Magnification::*, WindowsAndMessaging::*},
    },
    core::{BOOL, w},
};

// MagInitialize is process-wide. A second request must not wait for an old drag.
static SAMPLING: Mutex<()> = Mutex::new(());
thread_local! {
    static RESULT: Cell<Option<(u32, u32, Vec<u8>)>> = const { Cell::new(None) };
}

fn layout(h: MAGIMAGEHEADER) -> Option<(usize, usize)> {
    let row = (h.width as usize).checked_mul(4)?;
    let stride = h.stride as usize;
    let len = stride
        .checked_mul(h.height.checked_sub(1)? as usize)?
        .checked_add(row)?;
    if h.format != GUID_WICPixelFormat32bppRGBA
        || row == 0
        || stride < row
        || len > 32 * 1024 * 1024
        || (h.offset as usize).checked_add(len)? > h.cbSize
    {
        return None;
    }
    Some((row, len))
}

unsafe extern "system" fn receive(
    _: HWND,
    data: *mut c_void,
    h: MAGIMAGEHEADER,
    _: *mut c_void,
    _: MAGIMAGEHEADER,
    _: RECT,
    _: RECT,
    _: HRGN,
) -> BOOL {
    let Some((row, len)) = layout(h) else {
        return BOOL(0);
    };
    if data.is_null() {
        return BOOL(0);
    }
    let Some((w, height, mut rgba)) = RESULT.take() else {
        return BOOL(0);
    };
    if (h.width, h.height) == (w, height) && rgba.is_empty() {
        // The Magnifier owns the source only during this synchronous callback.
        // The format and the last byte of the last scanline were checked above.
        let src =
            unsafe { std::slice::from_raw_parts(data.cast::<u8>().add(h.offset as usize), len) };
        for line in src.chunks(h.stride as usize) {
            rgba.extend_from_slice(&line[..row]);
        }
    }
    RESULT.set(Some((w, height, rgba)));
    BOOL(0)
}

struct Session(HWND);
impl Drop for Session {
    fn drop(&mut self) {
        RESULT.set(None);
        unsafe {
            if !self.0.is_invalid() {
                let _ = DestroyWindow(self.0);
            }
            let _ = MagUninitialize();
        }
    }
}

/// Reads the Dock rectangle in physical pixels once on a worker thread. The
/// caller must exclude the Dock and its glass. Any failure leaves native glass.
pub fn sample(rect: WorkArea, excluded: &[HWND]) -> Option<Vec<u8>> {
    let _lock = SAMPLING.try_lock().ok()?;
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    if !(1..=16384).contains(&width)
        || !(1..=1024).contains(&height)
        || width * height > 8 * 1024 * 1024
        || excluded.is_empty()
        || excluded.iter().any(HWND::is_invalid)
    {
        return None;
    }
    unsafe {
        if !MagInitialize().as_bool() {
            return None;
        }
        let mut session = Session(HWND::default());
        // A clipped/off-monitor control may never paint. Alpha zero and
        // NOACTIVATE keep the short-lived host invisible and noninteractive.
        session.0 = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            w!("STATIC"),
            None,
            WS_POPUP,
            rect.left,
            rect.top,
            width,
            height,
            None,
            None,
            None,
            None,
        )
        .ok()?;
        SetLayeredWindowAttributes(session.0, Default::default(), 0, LWA_ALPHA).ok()?;
        let _ = ShowWindow(session.0, SW_SHOWNOACTIVATE);
        let mag = CreateWindowExW(
            Default::default(),
            WC_MAGNIFIER,
            None,
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            width,
            height,
            Some(session.0),
            None,
            None,
            None,
        )
        .ok()?;
        let mut filter = excluded.to_vec();
        filter.push(session.0);
        let region = RECT {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        if !MagSetWindowFilterList(
            mag,
            MW_FILTERMODE_EXCLUDE,
            filter.len().try_into().ok()?,
            filter.as_mut_ptr(),
        )
        .as_bool()
            || !MagSetImageScalingCallback(mag, Some(receive)).as_bool()
        {
            return None;
        }
        // MagSetWindowSource can call receive before returning. Only accept
        // that synchronous delivery, on this worker, with the exact dimensions.
        RESULT.set(Some((
            width as u32,
            height as u32,
            Vec::with_capacity((width * height * 4) as usize),
        )));
        if !MagSetWindowSource(mag, region).as_bool() {
            return None;
        }
        let (_, _, rgba) = RESULT.take()?;
        (!rgba.is_empty() && rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255))
            .then_some(rgba)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires interactive DWM"]
    fn sample_live_strip() {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let exclude = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        for width in [160, 95, 1016] {
            let result = sample(
                WorkArea {
                    left: 500,
                    top: 1100,
                    right: 500 + width,
                    bottom: 1211,
                },
                &[exclude],
            );
            assert_eq!(
                result.as_ref().map(Vec::len),
                Some(width as usize * 111 * 4)
            );
        }
        unsafe {
            DestroyWindow(exclude).unwrap();
            let _ = SetThreadDpiAwarenessContext(previous);
        }
    }
    #[test]
    fn callback_bounds_cover_padded_and_truncated_rows() {
        let mut h = MAGIMAGEHEADER {
            width: 3,
            height: 2,
            format: GUID_WICPixelFormat32bppRGBA,
            stride: 16,
            offset: 2,
            cbSize: 30,
        };
        assert_eq!(layout(h), Some((12, 28)));
        h.cbSize -= 1;
        assert_eq!(layout(h), None);
        h.stride = 8;
        assert_eq!(layout(h), None);
        h.height = 0;
        assert_eq!(layout(h), None);
    }
}
