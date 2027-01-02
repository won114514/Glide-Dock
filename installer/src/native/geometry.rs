//! Resize the native client area with the same frame clock as the wizard.
//! A GPUI resize alone keeps the top-left corner fixed on Windows.
use dock_platform_windows::{self as win, monitor::WorkArea};
use dock_ui::{
    chrome::hwnd,
    motion::{Motion, Track},
    theme::EXPAND,
};
use gpui::{App, Window};
use std::{cell::Cell, rc::Rc};
use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::{GetClientRect, GetWindowRect},
};

/// Desired client dimensions in DIP. The work area is in physical pixels.
pub(super) type Dimensions = (i32, i32);

#[derive(Default)]
pub(super) struct WindowSize {
    page: Option<Dimensions>,
    transition: Option<Transition>,
    pending: Rc<Cell<Option<WorkArea>>>,
}

struct Transition {
    from: WorkArea,
    to: WorkArea,
    scale: f32,
    previous: WorkArea,
}

fn target_rect(
    from: WorkArea,
    work: WorkArea,
    size: Dimensions,
    border: Dimensions,
    scale: f32,
) -> WorkArea {
    let physical = |dip: i32| (dip as f32 * scale).round() as i32;
    let fit = |wanted: i32, frame: i32, available: i32, min_dip: i32| {
        let limit = (available - physical(24))
            .max(physical(min_dip) + frame)
            .min(available);
        (physical(wanted) + frame).min(limit)
    };
    let width = fit(size.0, border.0, work.width(), 360);
    let height = fit(size.1, border.1, work.height(), 280);
    let left = (from.left + (from.width() - width) / 2).clamp(work.left, work.right - width);
    let top = (from.top + (from.height() - height) / 2).clamp(work.top, work.bottom - height);
    WorkArea {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

impl Transition {
    fn new(handle: HWND, size: Dimensions, scale: f32) -> Option<Self> {
        let mut outer = RECT::default();
        let mut inner = RECT::default();
        // SAFETY: both rects are valid out-parameters and this is the window's UI thread.
        unsafe {
            GetWindowRect(handle, &mut outer).ok()?;
            GetClientRect(handle, &mut inner).ok()?;
        }
        let from = WorkArea {
            left: outer.left,
            top: outer.top,
            right: outer.right,
            bottom: outer.bottom,
        };
        let border = (from.width() - inner.right, from.height() - inner.bottom);
        let work = win::monitor::metrics_for_window(handle).work;
        let to = target_rect(from, work, size, border, scale);
        (from != to).then_some(Self {
            from,
            to,
            scale,
            previous: from,
        })
    }

    fn at(&self, phase: f32) -> WorkArea {
        let lerp = |a: i32, b: i32| a + ((b - a) as f32 * phase).round() as i32;
        WorkArea {
            left: lerp(self.from.left, self.to.left),
            top: lerp(self.from.top, self.to.top),
            right: lerp(self.from.right, self.to.right),
            bottom: lerp(self.from.bottom, self.to.bottom),
        }
    }
}

impl WindowSize {
    pub(super) fn sync(&mut self, size: Dimensions, motion: &Motion, w: &Window, cx: &App) {
        // Initial placement is handled by WindowOptions. Leave manual resizing
        // alone between pages, including while new progress messages arrive.
        let Some(last) = self.page.replace(size) else {
            return;
        };
        if last == size && self.transition.is_none() {
            return;
        }
        let handle = hwnd(w);
        if handle.0.is_null()
            || w.is_maximized()
            || w.is_fullscreen()
            || win::is_window_iconic(handle)
            || win::is_window_in_move_size(handle) == Some(true)
        {
            self.pending.set(None);
            self.transition = None;
            return;
        }
        if last != size
            || self
                .transition
                .as_ref()
                .is_some_and(|t| t.scale != w.scale_factor())
        {
            self.pending.set(None);
            motion.restart(Track::Window);
            self.transition = Transition::new(handle, size, w.scale_factor());
        }
        let Some(t) = &mut self.transition else {
            return;
        };
        let phase = motion.enter(Track::Window, EXPAND);
        let rect = t.at(phase);
        if rect != t.previous {
            t.previous = rect;
            // SetWindowPos synchronously dispatches WM_SIZE. Run it outside
            // GPUI's draw borrow, keeping only the newest pending rectangle.
            if self.pending.replace(Some(rect)).is_none() {
                let pending = Rc::downgrade(&self.pending);
                cx.foreground_executor()
                    .spawn(async move {
                        if let Some(rect) = pending.upgrade().and_then(|p| p.take()) {
                            win::set_bounds(
                                handle,
                                rect.left,
                                rect.top,
                                rect.width() as u32,
                                rect.height() as u32,
                                false,
                            );
                        }
                    })
                    .detach();
            }
        }
        if phase >= 1. {
            self.transition = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_center_and_client_size_on_scaled_monitors() {
        let work = WorkArea {
            left: -3840,
            top: -1080,
            right: 0,
            bottom: 1030,
        };
        let from = WorkArea {
            left: -2330,
            top: -302,
            right: -1470,
            bottom: 398,
        };
        for scale in [1., 1.25, 1.5, 1.75, 2., 2.5, 3.] {
            let to = target_rect(from, work, (448, 352), (20, 10), scale);
            assert_eq!(to.width(), (448. * scale).round() as i32 + 20);
            assert_eq!(to.height(), (352. * scale).round() as i32 + 10);
            assert!((to.left + to.right - from.left - from.right).abs() <= 1);
            assert!((to.top + to.bottom - from.top - from.bottom).abs() <= 1);
        }
    }

    #[test]
    fn expansion_stays_clear_of_taskbar_and_screen_edges() {
        let work = WorkArea {
            left: -1024,
            top: 0,
            right: 0,
            bottom: 680,
        };
        let from = WorkArea {
            left: -660,
            top: 210,
            right: 0,
            bottom: 680,
        };
        let to = target_rect(from, work, (548, 492), (16, 8), 1.75);
        assert!(to.left >= work.left && to.top >= work.top);
        assert_eq!((to.right, to.bottom), (work.right, work.bottom));
        assert!(to.height() >= 490);
    }
}
