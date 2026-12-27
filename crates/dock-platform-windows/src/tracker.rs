//! Event-driven top-level window tracking.
//!
//! The dock installs one `SetWinEventHook` for create/show/hide/destroy and
//! re-scans visible windows only when such an event arrives. Animation never
//! polls process state to decide whether a launch succeeded.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE,
    EVENT_SYSTEM_ARRANGMENTPREVIEW, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GA_ROOT,
    GetAncestor, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

/// Message posted by the tracker; wparam is the window's process id.
pub const WM_APP_WINDOW_EVENT: u32 = 0x8000 + 2;
/// Message posted by the background launch worker.
pub const WM_APP_LAUNCH_RESULT: u32 = 0x8000 + 3;
/// Message posted when the foreground window or minimize state changes.
pub const WM_APP_FOREGROUND_CHANGED: u32 = 0x8000 + 11;
/// Message posted when the foreground window changes bounds.
pub const WM_APP_DISPLAY_STATE: u32 = 0x8000 + 12;
/// Uncoalesced move/size transitions. WPARAM is 1 on entry, 0 on exit.
/// LPARAM identifies the window being moved.
pub const WM_APP_MOVE_SIZE: u32 = 0x8000 + 19;
/// Shell arrangement hint. LPARAM may be null or identify the dragged window.
pub const WM_APP_SNAP_PREVIEW: u32 = 0x8000 + 22;

static NOTIFY_HWND: AtomicIsize = AtomicIsize::new(0);
static WINDOW_EVENT_PENDING: AtomicBool = AtomicBool::new(false);
static DISPLAY_EVENT_PENDING: AtomicBool = AtomicBool::new(false);
static FOREGROUND_EVENT_PENDING: AtomicBool = AtomicBool::new(false);
static LAST_FOREGROUND_HWND: AtomicIsize = AtomicIsize::new(0);
static MOVING_HWND: AtomicIsize = AtomicIsize::new(0);

// Out-of-context hooks run on the installing UI thread. A background window
// can move without taking focus. Remember the old sources as well as the
// current capsule so a window leaving the glass invalidates its last frame.
#[derive(Default)]
struct LensWatch {
    owner: HWND,
    bounds: RECT,
    sources: Vec<HWND>,
}
thread_local! {
    static LENS_WATCH: RefCell<LensWatch> = RefCell::new(LensWatch::default());
}

pub(crate) fn watch_lens(owner: HWND, bounds: RECT, sources: impl Iterator<Item = HWND>) {
    LENS_WATCH.with_borrow_mut(|watch| {
        watch.owner = owner;
        watch.bounds = bounds;
        watch.sources.clear();
        watch.sources.extend(sources);
    });
}

pub(crate) fn clear_lens_watch(owner: HWND) {
    LENS_WATCH.with_borrow_mut(|watch| {
        if watch.owner == owner {
            *watch = LensWatch::default();
        }
    });
}

fn affects_lens(hwnd: HWND) -> bool {
    let (active, bounds, known) = LENS_WATCH.with_borrow(|watch| {
        (
            !watch.owner.is_invalid(),
            watch.bounds,
            watch.sources.contains(&hwnd),
        )
    });
    let mut r = RECT::default();
    active
        && (known
            || (unsafe { IsWindowVisible(hwnd) }.as_bool()
                && unsafe { GetWindowRect(hwnd, &mut r) }.is_ok()
                && r.left < bounds.right
                && r.right > bounds.left
                && r.top < bounds.bottom
                && r.bottom > bounds.top))
}

#[test]
fn lens_source_is_tracked_until_it_leaves_or_the_owner_retires() {
    let old = HWND(0x123 as _);
    let next = HWND(0x456 as _);
    let source = HWND(0x789 as _);
    watch_lens(old, RECT::default(), [source].into_iter());
    assert!(affects_lens(source));
    watch_lens(next, RECT::default(), [source].into_iter());
    clear_lens_watch(old);
    assert!(affects_lens(source));
    watch_lens(next, RECT::default(), std::iter::empty());
    assert!(!affects_lens(source));
    clear_lens_watch(next);
    assert!(!affects_lens(source));
}

/// Clears the coalescing latch for [`WM_APP_WINDOW_EVENT`] when the message is handled.
pub fn clear_window_event_pending() {
    WINDOW_EVENT_PENDING.store(false, Ordering::Release);
}

/// Clears the coalescing latch for [`WM_APP_DISPLAY_STATE`] when the message is handled.
pub fn clear_display_event_pending() {
    DISPLAY_EVENT_PENDING.store(false, Ordering::Release);
}

/// Clears the coalescing latch for [`WM_APP_FOREGROUND_CHANGED`] and returns the
/// most recent foreground `HWND` observed by the WinEvent hook.
#[must_use]
pub fn take_pending_foreground_hwnd(fallback: HWND) -> HWND {
    FOREGROUND_EVENT_PENDING.store(false, Ordering::Release);
    let raw = LAST_FOREGROUND_HWND.load(Ordering::Acquire);
    if raw != 0 {
        HWND(raw as *mut _)
    } else {
        fallback
    }
}

/// Owns the WinEvent hooks for the lifetime of the dock.
pub struct WindowTracker {
    object_hook: HWINEVENTHOOK,
    foreground_hook: HWINEVENTHOOK,
    minimize_hook: HWINEVENTHOOK,
    movesize_hook: HWINEVENTHOOK,
    preview_hook: HWINEVENTHOOK,
    location_hook: HWINEVENTHOOK,
}

impl WindowTracker {
    /// Installs the tracker. Callbacks only post messages; they never touch
    /// application state from the Win32 callback thread.
    #[must_use]
    pub fn install(notify: HWND) -> Option<Self> {
        WINDOW_EVENT_PENDING.store(false, Ordering::Release);
        DISPLAY_EVENT_PENDING.store(false, Ordering::Release);
        FOREGROUND_EVENT_PENDING.store(false, Ordering::Release);
        LAST_FOREGROUND_HWND.store(0, Ordering::Release);
        MOVING_HWND.store(0, Ordering::Release);
        NOTIFY_HWND.store(notify.0 as isize, Ordering::SeqCst);
        let object_hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_HIDE,
                None,
                Some(window_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        let foreground_hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(foreground_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        let minimize_hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_MINIMIZESTART,
                EVENT_SYSTEM_MINIMIZEEND,
                None,
                Some(foreground_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        let movesize_hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_MOVESIZESTART,
                EVENT_SYSTEM_MOVESIZEEND,
                None,
                Some(movesize_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        let preview_hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_ARRANGMENTPREVIEW,
                EVENT_SYSTEM_ARRANGMENTPREVIEW,
                None,
                Some(preview_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        let location_hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(location_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if object_hook.0.is_null()
            && foreground_hook.0.is_null()
            && minimize_hook.0.is_null()
            && movesize_hook.0.is_null()
            && location_hook.0.is_null()
        {
            NOTIFY_HWND.store(0, Ordering::SeqCst);
            tracing::warn!("SetWinEventHook failed; running state will only be seeded once");
            return None;
        }
        Some(Self {
            object_hook,
            foreground_hook,
            minimize_hook,
            movesize_hook,
            preview_hook,
            location_hook,
        })
    }

    /// Returns `true` when a visible top-level window already belongs to `path`.
    #[must_use]
    pub fn has_visible_window(path: &str) -> bool {
        crate::system::has_visible_window(path)
    }
}

impl Drop for WindowTracker {
    fn drop(&mut self) {
        NOTIFY_HWND.store(0, Ordering::SeqCst);
        WINDOW_EVENT_PENDING.store(false, Ordering::Release);
        DISPLAY_EVENT_PENDING.store(false, Ordering::Release);
        FOREGROUND_EVENT_PENDING.store(false, Ordering::Release);
        LAST_FOREGROUND_HWND.store(0, Ordering::Release);
        MOVING_HWND.store(0, Ordering::Release);
        unsafe {
            for hook in [
                self.object_hook,
                self.foreground_hook,
                self.minimize_hook,
                self.movesize_hook,
                self.preview_hook,
                self.location_hook,
            ] {
                if !hook.0.is_null() {
                    let _ = UnhookWinEvent(hook);
                }
            }
        }
    }
}

unsafe extern "system" fn foreground_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let notify = NOTIFY_HWND.load(Ordering::SeqCst);
    if notify == 0 {
        return;
    }
    LAST_FOREGROUND_HWND.store(hwnd.0 as isize, Ordering::Release);
    if FOREGROUND_EVENT_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut pid = 0u32;
    if !hwnd.0.is_null() {
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
    }
    let posted = unsafe {
        PostMessageW(
            Some(HWND(notify as *mut _)),
            WM_APP_FOREGROUND_CHANGED,
            WPARAM(pid as usize),
            LPARAM(hwnd.0 as isize),
        )
    };
    if posted.is_err() {
        FOREGROUND_EVENT_PENDING.store(false, Ordering::Release);
    }
}

unsafe extern "system" fn window_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 || id_child != 0 || hwnd.0.is_null() {
        return;
    }
    // Ignore events for child HWNDs (controls, IME windows, ...). Only a
    // top-level create/show/hide/destroy can change the visible-window set.
    // A destroyed window may no longer resolve its root; let that event through
    // so the running dot can turn off.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if !root.0.is_null() && root != hwnd {
        return;
    }
    let notify = NOTIFY_HWND.load(Ordering::SeqCst);
    if notify == 0 {
        return;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return;
    }
    if WINDOW_EVENT_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let posted = unsafe {
        PostMessageW(
            Some(HWND(notify as *mut _)),
            WM_APP_WINDOW_EVENT,
            WPARAM(pid as usize),
            LPARAM(0),
        )
    };
    if posted.is_err() {
        WINDOW_EVENT_PENDING.store(false, Ordering::Release);
    }
}

unsafe extern "system" fn movesize_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let notify = NOTIFY_HWND.load(Ordering::SeqCst);
    if notify == 0 || hwnd.is_invalid() {
        return;
    }
    let starting = event == EVENT_SYSTEM_MOVESIZESTART;
    if starting {
        MOVING_HWND.store(hwnd.0 as isize, Ordering::Release);
    } else {
        let _ =
            MOVING_HWND.compare_exchange(hwnd.0 as isize, 0, Ordering::AcqRel, Ordering::Acquire);
    }
    // A pending location change must never swallow either end of a drag.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(notify as *mut _)),
            WM_APP_MOVE_SIZE,
            WPARAM(usize::from(starting)),
            LPARAM(hwnd.0 as isize),
        );
    }
}

unsafe extern "system" fn preview_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let notify = NOTIFY_HWND.load(Ordering::Acquire);
    if notify != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(notify as *mut _)),
                WM_APP_SNAP_PREVIEW,
                WPARAM(0),
                LPARAM(hwnd.0 as isize),
            );
        }
    }
}

unsafe extern "system" fn location_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 || id_child != 0 || hwnd.0.is_null() {
        return;
    }
    let foreground = unsafe { GetForegroundWindow() };
    let moving = MOVING_HWND.load(Ordering::Acquire);
    let is_moving = moving != 0 && hwnd.0 as isize == moving;
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if !root.0.is_null() && root != hwnd {
        return;
    }
    if hwnd != foreground && !is_moving && !affects_lens(hwnd) {
        return;
    }
    let notify = NOTIFY_HWND.load(Ordering::SeqCst);
    if notify == 0 {
        return;
    }
    if DISPLAY_EVENT_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let posted = unsafe {
        PostMessageW(
            Some(HWND(notify as *mut _)),
            WM_APP_DISPLAY_STATE,
            WPARAM(0),
            LPARAM(0),
        )
    };
    if posted.is_err() {
        DISPLAY_EVENT_PENDING.store(false, Ordering::Release);
    }
}
