//! One finite animation timeline per GPUI window. Time starts at the first
//! rendered frame, never at the click or while the window is being constructed.
use crate::theme::{PAGE, PAGE_OPACITY, POPUP, POPUP_OPACITY};
use gpui::{Div, Window, div, prelude::*, px};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

/// Same scoped identity used by GPUI for the control's pointer events.
pub type ControlId = (&'static str, usize);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Track {
    Window,
    Page,
    Navigation,
    Popup,
    Toast,
    Fold,
    Progress,
    Selection(&'static str),
    Press(&'static str),
    ControlPosition(&'static str),
    SearchExpansion,
    Hover(ControlId),
    Held(ControlId),
    Button(&'static str),
    Tab(bool, usize),
}

struct Segment {
    from: f32,
    to: f32,
    value: f32,
    elapsed: Duration,
    used: bool,
}

impl Segment {
    fn new(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            value,
            elapsed: Duration::ZERO,
            used: false,
        }
    }

    fn sample(&mut self, target: f32, duration: Duration, dt: Duration, enabled: bool) -> f32 {
        if !enabled || duration.is_zero() {
            *self = Self::new(target);
        } else if self.to != target && (self.to - self.value) * (target - self.to) <= 0. {
            // On rapid reversal resume from the last *displayed* position.
            self.from = self.value;
            self.to = target;
            self.elapsed = Duration::ZERO;
        } else if !self.used && self.value != self.to {
            // A download can report a newer target every frame. Extend an
            // in-flight move in the same direction without resetting its clock.
            self.to = target;
            self.elapsed += dt;
            let x = (self.elapsed.as_secs_f32() / duration.as_secs_f32()).min(1.);
            // Smoothstep has no velocity discontinuity at the two resting positions.
            let t = x * x * (3. - 2. * x);
            self.value = if x >= 1. {
                self.to
            } else {
                self.from + (self.to - self.from) * t
            };
        }
        self.used = true;
        self.value
    }
}

#[derive(Default)]
pub struct Motion {
    tracks: RefCell<HashMap<Track, Segment>>,
    last_frame: Cell<Option<Instant>>,
    step: Cell<Duration>,
    enabled: Cell<bool>,
    fold_height: Rc<Cell<f32>>,
}

impl Motion {
    pub fn is_active(&self) -> bool {
        self.last_frame.get().is_some()
    }

    pub fn begin(&self, enabled: bool) {
        // A slow first glyph upload or a native modal loop must not consume the
        // whole animation. Drop idle time and bound the distance of a single step.
        let dt = self
            .last_frame
            .take()
            .map_or(Duration::ZERO, |last| last.elapsed());
        self.begin_step(enabled, dt);
    }

    /// A fixed frame interval lets headless previews use exactly the same
    /// trajectories as the window without a second animation clock.
    pub fn begin_step(&self, enabled: bool, dt: Duration) {
        self.enabled.set(enabled);
        self.step.set(dt.min(Duration::from_millis(40)));
    }

    /// Custom motion curves share the window's bounded frame interval.
    pub fn frame_delta(&self) -> Duration {
        self.step.get()
    }

    pub fn value(&self, key: Track, target: f32, duration: Duration) -> f32 {
        self.sample(key, target, target, duration)
    }

    pub fn flag(&self, key: Track, on: bool, duration: Duration) -> f32 {
        self.value(key, if on { 1. } else { 0. }, duration)
    }

    /// A page replacement never blanks the window, even on repeated navigation.
    pub fn page_opacity(&self) -> f32 {
        self.sample(Track::Page, PAGE_OPACITY, 1., PAGE)
    }

    pub fn overlay_opacity(&self, key: Track) -> f32 {
        POPUP_OPACITY + (1. - POPUP_OPACITY) * self.enter(key, POPUP)
    }

    pub fn enter(&self, key: Track, duration: Duration) -> f32 {
        self.sample(key, 0., 1., duration)
    }

    fn sample(&self, key: Track, initial: f32, target: f32, duration: Duration) -> f32 {
        let mut tracks = self.tracks.borrow_mut();
        let segment = tracks.entry(key).or_insert_with(|| Segment::new(initial));
        // Every navigation click is a new destination, even in the same
        // direction. Reusing elapsed progress would jump on the first frame.
        if key == Track::Navigation && segment.to != target {
            *segment = Segment::new(segment.value);
        }
        segment.sample(target, duration, self.step.get(), self.enabled.get())
    }

    pub fn restart(&self, key: Track) {
        self.tracks.borrow_mut().remove(&key);
    }

    /// Measure the inner content at natural height while clipping the outer
    /// container. This also accommodates long paths and wrapped setting rows.
    pub fn fold(&self, body: Div, phase: f32) -> Div {
        let height = self.fold_height.clone();
        div()
            .w_full()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .when(phase < 1., |box_| {
                box_.h(px(height.get() * phase)).overflow_hidden()
            })
            .child(body.flex_shrink_0().w_full())
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(b) = bounds.first() {
                    height.set(b.size.height.into());
                }
            })
    }

    /// Retire unused tracks and reset the once-per-frame sampling flags.
    pub fn pending(&self) -> bool {
        let mut moving = false;
        self.tracks.borrow_mut().retain(|_, track| {
            if !track.used {
                return false;
            }
            moving |= track.value != track.to;
            track.used = false;
            true
        });
        moving
    }

    /// Called once, after building the element tree. Idle windows have no timer.
    pub fn finish(&self, w: &Window) {
        self.finish_with_pending(w, false);
    }

    /// Include frame work outside the standard tracks, e.g. a wheel glide.
    pub fn finish_with_pending(&self, w: &Window, extra: bool) {
        if self.pending() || extra {
            self.last_frame.set(Some(Instant::now()));
            w.request_animation_frame();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const LENGTH: Duration = Duration::from_millis(200);
    #[test]
    fn first_frame_reversal_and_settling() {
        let mut a = Segment::new(0.);
        assert_eq!(a.sample(1., LENGTH, Duration::from_secs(2), true), 0.);
        a.used = false;
        assert_eq!(a.sample(1., LENGTH, LENGTH / 2, true), 0.5);
        assert_eq!(a.sample(0., LENGTH, Duration::ZERO, true), 0.5);
        a.used = false;
        assert_eq!(a.sample(0., LENGTH, LENGTH / 2, true), 0.25);
        a.used = false;
        assert_eq!(a.sample(0., LENGTH, LENGTH / 2, true), 0.);
    }
    #[test]
    fn progress_keeps_moving_during_frequent_updates() {
        let mut bar = Segment::new(0.);
        for n in 1..=10 {
            let target = n as f32 / 10.;
            let before = bar.value;
            bar.used = false;
            let shown = bar.sample(target, LENGTH, LENGTH / 10, true);
            assert!(shown <= target && (n == 1 || shown > before));
        }
        bar.used = false;
        assert_eq!(bar.sample(1., LENGTH, LENGTH, true), 1.);
    }
    #[test]
    fn transitions_remain_readable_and_stop_on_reduced_motion() {
        let motion = Motion::default();
        for _ in 0..3 {
            motion.begin(true);
            motion.restart(Track::Page);
            motion.restart(Track::Popup);
            assert!((0.9..1.).contains(&motion.page_opacity()));
            assert!((0.85..1.).contains(&motion.overlay_opacity(Track::Popup)));
            assert!(motion.pending());
        }
        motion.begin(false);
        assert_eq!(motion.page_opacity(), 1.);
        assert_eq!(motion.overlay_opacity(Track::Popup), 1.);
        assert!(!motion.pending());
    }

    #[test]
    fn idle_or_hidden_tracks_never_keep_a_frame_alive() {
        let motion = Motion::default();
        motion.begin(true);
        assert_eq!(motion.enter(Track::Page, LENGTH), 0.);
        assert!(motion.pending());
        motion.begin(true);
        assert!(!motion.pending());
        motion.begin(false);
        assert_eq!(motion.enter(Track::Page, LENGTH), 1.);
        assert_eq!(motion.flag(Track::Fold, true, LENGTH), 1.);
        assert_eq!(motion.flag(Track::Fold, false, LENGTH), 0.);
        assert!(!motion.pending());
    }
}
