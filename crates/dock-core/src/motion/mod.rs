//! Layered motion system.
//!
//! Five independent channels feed one [`MotionSnapshot`]:
//!
//! * **Hover** — Glide Zoom, Bounce, Wave, Fluid Press, Glow, Perspective.
//! * **Interaction** — Fluid Press plus Bounce/Glow click accents.
//! * **Launch** — four launch timelines and the waiting/settling state machine.
//! * **Status** — waiting breathing dot and fixed running dot.
//! * **Composition** — multiplies scales, adds offsets and picks light effects
//!   without letting one layer overwrite another.
//!
//! The engine is pure: it never calls the launcher, the window tracker or the
//! renderer. The app feeds pointer/window events and asks for a snapshot.

pub mod tuning;

mod compose;
mod hover;
mod launch;
mod pose;
mod press;
mod status;

use std::collections::{BTreeSet, HashMap};

use crate::animation::{MAX_FRAME_DT, Spring, StepOutcome};
use crate::geometry::Point;
use crate::layout::{DockGeometry, LayoutMode, Metrics, drag_preview_slot_centers};
use crate::magnification::{MagnificationController, MagnificationSettings};
use crate::models::{DockItem, HoverPreset, ItemKind, LaunchPreset};
use pose::{HoverPose, HoverTrack};

pub use status::waiting_opacity;
pub use tuning::MotionTuning;

use compose::{ComposeInput, compose};
use hover::{
    WaveState, bounce_lift, fluid_hover_scale, glow_breathing, perspective_target_at,
    pointer_in_band,
};
use launch::{LaunchPhase, LaunchState, nudge_distance};
use press::{PressAccent, PressFrame, PressState};
use status::status_frame;
use tuning::MAX_OFFSET_DIP;

/// An expanding ring rendered around an icon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RippleMotion {
    /// Ring radius in device pixels.
    pub radius: f32,
    /// Ring width in device pixels.
    pub width: f32,
    /// Ring opacity in `0..=1`.
    pub opacity: f32,
}

/// Per-icon transforms and status for one rendered frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IconMotion {
    /// Scale multiplier applied on top of the hover layout base.
    pub scale: f32,
    /// Horizontal displacement in device pixels.
    pub offset_x: f32,
    /// Vertical displacement in device pixels (negative is up).
    pub offset_y: f32,
    /// Tilt around the X axis, in degrees.
    pub tilt_x_deg: f32,
    /// Tilt around the Y axis, in degrees.
    pub tilt_y_deg: f32,
    /// Blue-violet glow strength in `0..=1`.
    pub glow: f32,
    /// Optional expanding ring.
    pub ripple: Option<RippleMotion>,
    /// Waiting-dot opacity, when the item is waiting for a window.
    pub waiting_opacity: Option<f32>,
    /// Whether the fixed running dot may be drawn.
    pub running_dot_allowed: bool,
}

impl Default for IconMotion {
    fn default() -> Self {
        Self {
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            tilt_x_deg: 0.0,
            tilt_y_deg: 0.0,
            glow: 0.0,
            ripple: None,
            waiting_opacity: None,
            running_dot_allowed: true,
        }
    }
}

/// Everything the app needs for one frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MotionSnapshot {
    // Pre-composition values; commit these only after presentation succeeds.
    hover: Vec<HoverPose>,
    /// Hover scales aligned with the item list, fed to `FrameLayout`.
    pub layout_scales: Vec<f32>,
    /// Layout mode matching the active hover preset.
    pub layout_mode: LayoutMode,
    /// Per-icon render transforms aligned with the item list.
    pub icons: Vec<IconMotion>,
    /// `true` when any channel changed on this tick (including the final settle frame).
    pub changed: bool,
    /// Earliest discrete deadline (seconds from now) when no continuous loop is running.
    pub next_deadline_s: Option<f32>,
    /// `true` while any channel still needs continuous frames.
    pub active: bool,
}

/// One item's private motion state.
#[derive(Debug, Clone)]
struct ItemMotion {
    hover_scale: Spring,
    hover_lift: Spring,
    tilt_x: Spring,
    tilt_y: Spring,
    glow: Spring,
    drag_offset_x: Spring,
    press: PressState,
    launch: LaunchState,
}

impl Default for ItemMotion {
    fn default() -> Self {
        Self {
            hover_scale: Spring::new(1.0),
            hover_lift: Spring::new(0.0),
            tilt_x: Spring::new(0.0),
            tilt_y: Spring::new(0.0),
            glow: Spring::new(0.0),
            drag_offset_x: Spring::new(0.0),
            press: PressState::default(),
            launch: LaunchState::default(),
        }
    }
}

impl ItemMotion {
    fn clear_hover(&mut self) {
        self.hover_scale = Spring::new(1.0);
        self.hover_lift = Spring::new(0.0);
        self.tilt_x = Spring::new(0.0);
        self.tilt_y = Spring::new(0.0);
        self.glow = Spring::new(0.0);
    }

    fn advance_hover(&mut self, dt: f32, tuning: &MotionTuning, separator: bool) -> StepOutcome {
        if separator {
            let changed = self.hover_scale.value != 1.0
                || self.hover_lift.value != 0.0
                || self.tilt_x.value != 0.0
                || self.tilt_y.value != 0.0
                || self.glow.value != 0.0;
            self.clear_hover();
            return StepOutcome {
                changed,
                active: false,
            };
        }
        let mut result = self
            .glow
            .step_outcome(dt, tuning.stiffness, tuning.damping.max(0.85));
        for (spring, stiffness) in [
            (&mut self.hover_scale, tuning.stiffness),
            (&mut self.hover_lift, tuning.bounce_stiffness),
            (&mut self.tilt_x, tuning.perspective_stiffness),
            (&mut self.tilt_y, tuning.perspective_stiffness),
        ] {
            let out = spring.step_outcome(dt, stiffness, tuning.damping);
            result.active |= out.active;
            result.changed |= out.changed;
        }
        result
    }
}

/// The animation engine owned by the dock.
#[derive(Debug, Clone)]
pub struct MotionEngine {
    tuning: MotionTuning,
    item_ids: Vec<u32>,
    item_states: Vec<ItemMotion>,
    item_index: HashMap<u32, usize>,
    cursor: Option<Point>,
    hovered: Option<usize>,
    glow_started: f64,
    hover_track: HoverTrack,
    wave: WaveState,
    was_wave_active: bool,
    had_active_channel: bool,
    drag_active: bool,
    magnification: MagnificationController,
    nudges_scratch: Vec<f32>,
    wave_scales_scratch: Vec<f32>,
    prev_wave_scales: Vec<f32>,
}

impl MotionEngine {
    /// Creates an engine with the given tuning.
    #[must_use]
    pub fn new(tuning: MotionTuning) -> Self {
        Self {
            tuning,
            item_ids: Vec::new(),
            item_states: Vec::new(),
            item_index: HashMap::new(),
            cursor: None,
            hovered: None,
            glow_started: 0.0,
            hover_track: HoverTrack::default(),
            wave: WaveState::default(),
            was_wave_active: false,
            had_active_channel: false,
            drag_active: false,
            magnification: MagnificationController::new(),
            nudges_scratch: Vec::new(),
            wave_scales_scratch: Vec::new(),
            prev_wave_scales: Vec::new(),
        }
    }

    /// Applies new configuration/preset selection.
    pub fn apply_config(&mut self, tuning: MotionTuning, now: f64) {
        let preset_changed = tuning.hover_preset != self.tuning.hover_preset;
        if preset_changed || !tuning.hover_enabled || !tuning.enabled {
            self.hover_track.clear();
        }
        self.tuning = tuning;
        if preset_changed {
            self.wave.reset();
            self.was_wave_active = false;
            if self.tuning.hover_preset == HoverPreset::Wave
                && let Some(index) = self.hovered
            {
                self.wave.trigger(now, index);
            }
            self.glow_started = now;
        }
        if !self.tuning.enabled {
            self.settle_all();
        }
    }

    /// Forgets every item, used when the configuration is reloaded.
    pub fn reset_items(&mut self) {
        self.item_ids.clear();
        self.item_states.clear();
        self.item_index.clear();
        self.clear_interactions();
    }

    /// Clears transient input and poses when hiding, retaining launch state.
    pub fn clear_interactions(&mut self) {
        self.cursor = None;
        self.hovered = None;
        self.drag_active = false;
        self.settle_all();
    }

    /// Commits only a frame accepted by the presenter. A busy GPU may drop later samples.
    pub fn mark_presented(&mut self, snapshot: &MotionSnapshot) {
        if self.tuning.enabled && self.tuning.hover_enabled {
            self.hover_track.present(&snapshot.hover);
        }
    }

    /// Pins all hover transforms, including the neighbouring icons and capsule reflow.
    pub fn hold_hover(&mut self, target: u32) {
        if !self.tuning.enabled
            || !self.tuning.hover_enabled
            || !self.hover_track.hold(target, &self.item_ids)
        {
            return;
        }
        self.cursor = None;
        self.hovered = None;
        self.reset_hover_channels();
    }

    /// Transfer an open menu to another item without replaying pointer enter
    /// from zero. Use the normal preset targets, centred on the new slot so
    /// even an edge icon can reach the top of the magnification field.
    pub fn retarget_hover(
        &mut self,
        now: f64,
        target: u32,
        cursor: Point,
        items: &[DockItem],
        geometry: &DockGeometry,
        metrics: &Metrics,
    ) {
        if !self.tuning.enabled
            || !self.tuning.hover_enabled
            || !self
                .item_ids
                .iter()
                .copied()
                .eq(items.iter().map(|item| item.id))
            || geometry.slot_centers_slice().len() != items.len()
            || !self.hover_track.hold(target, &self.item_ids)
        {
            return;
        }
        let Some(&slot) = self.item_index.get(&target) else {
            return;
        };
        self.cursor = Some(cursor);
        self.update_hover_targets(items, Some(slot), geometry, metrics);
        self.cursor = None;
        self.hovered = None;
        let centers = geometry.slot_centers_slice();
        let radius = metrics.range_slots * (metrics.icon + metrics.gap);
        if self.tuning.hover_preset == HoverPreset::Wave {
            hover::fill_wave_weights(
                &mut self.wave_scales_scratch,
                slot,
                items.len(),
                self.tuning.range_slots,
            );
        }
        let targets = self.item_states.iter().enumerate().map(|(index, state)| {
            let scale = if items[index].kind == ItemKind::Separator {
                1.0
            } else {
                match self.tuning.hover_preset {
                    HoverPreset::GlideZoom => crate::magnification::target_scale(
                        centers[slot],
                        centers[index],
                        self.tuning.max_scale,
                        radius,
                    ),
                    HoverPreset::Wave => {
                        1.0 + (self.tuning.max_scale - 1.0) * self.wave_scales_scratch[index]
                    }
                    _ => state.hover_scale.target,
                }
            };
            HoverPose {
                id: items[index].id,
                scale,
                lift: state.hover_lift.target,
                tilt_x: state.tilt_x.target,
                tilt_y: state.tilt_y.target,
                glow: state.glow.target,
            }
        });
        self.hover_track.retarget(now, targets);
        self.reset_hover_channels();
    }

    /// The popup must clear the fully expanded destination, including edge
    /// reflow, before the first frame of a menu-to-menu transition.
    #[must_use]
    pub fn menu_target_bounds(
        &self,
        target: u32,
        geometry: &DockGeometry,
        metrics: &Metrics,
    ) -> Option<crate::geometry::Rect> {
        if !self.hover_track.held() {
            return None;
        }
        let slot = *self.item_index.get(&target)?;
        let mode = if self.tuning.hover_preset == HoverPreset::GlideZoom {
            LayoutMode::Stretch
        } else {
            LayoutMode::FixedCapsule
        };
        self.hover_track
            .target_bounds(slot, geometry, metrics, mode)
    }

    /// Starts following the current pointer, blending from the menu's stationary pose.
    pub fn release_hover(&mut self, now: f64) {
        self.hover_track.release(now);
    }

    /// Forced menu dismissal invalidates coordinates and must not start an exit animation.
    pub fn cancel_hover_hold(&mut self) {
        self.hover_track.clear();
    }

    /// Updates pointer state. `hovered` is an index into the current item list.
    pub fn set_pointer(&mut self, now: f64, cursor: Option<Point>, hovered: Option<usize>) {
        if self.hover_track.held() {
            return;
        }
        self.cursor = cursor;
        if self.hovered == hovered {
            return;
        }
        self.hovered = hovered;
        // The wave channel is sampled only by the Wave preset; running it for the
        // others would keep the frame timer alive for a pose nobody sees.
        let wave_preset = self.tuning.hover_preset == HoverPreset::Wave;
        if let Some(index) = hovered {
            self.glow_started = now;
            if wave_preset {
                self.wave.trigger(now, index);
            }
        } else if wave_preset {
            self.wave.leave(now);
        }
    }

    fn ensure_state_mut(&mut self, id: u32) -> &mut ItemMotion {
        let index = if let Some(&existing) = self.item_index.get(&id) {
            existing
        } else {
            self.hover_track.clear();
            let next = self.item_states.len();
            self.item_ids.push(id);
            self.item_states.push(ItemMotion::default());
            self.item_index.insert(id, next);
            next
        };
        &mut self.item_states[index]
    }

    fn state_mut(&mut self, id: u32) -> Option<&mut ItemMotion> {
        let index = *self.item_index.get(&id)?;
        self.item_states.get_mut(index)
    }

    fn state_ref(&self, id: u32) -> Option<&ItemMotion> {
        let index = *self.item_index.get(&id)?;
        self.item_states.get(index)
    }

    /// Pointer went down on `id`.
    pub fn pointer_down(&mut self, now: f64, id: u32) {
        if !self.tuning.enabled {
            return;
        }
        let item = self.ensure_state_mut(id);
        let current = item.press.sample_scale(now);
        item.press.pointer_down(now, current);
    }

    /// Pointer went up on `id`.
    ///
    /// The accent is chosen from the selected hover preset. When the selected
    /// launch preset already provides the same effect the accent is suppressed
    /// so the two channels do not double up.
    pub fn pointer_up(&mut self, now: f64, id: u32) {
        if !self.tuning.enabled {
            return;
        }
        let launch = self
            .tuning
            .launch_enabled
            .then_some(self.tuning.launch_preset);
        let accent = match (self.tuning.hover_preset, launch) {
            (HoverPreset::Bounce, Some(LaunchPreset::TripleBounce)) => None,
            (HoverPreset::Glow, Some(LaunchPreset::RippleLaunch)) => None,
            (HoverPreset::Bounce, _) => Some(PressAccent::BounceDouble),
            (HoverPreset::Glow, _) => Some(PressAccent::GlowWave),
            _ => None,
        };
        if let Some(item) = self.state_mut(id) {
            item.press.pointer_up(now, accent);
        }
    }

    /// Cancels a press (drag, capture loss, window deactivation).
    pub fn cancel_press(&mut self, now: f64, id: u32) {
        if let Some(item) = self.state_mut(id) {
            item.press.cancel(now);
        }
    }
    /// Cancels every pressed item (capture lost).
    pub fn cancel_all_presses(&mut self, now: f64) {
        for item in &mut self.item_states {
            item.press.cancel(now);
        }
    }

    /// Starts the launch visual timeline for `id`.
    ///
    /// `confirmed` is the app's pre-launch window snapshot; it only affects the
    /// phase that follows the animation. Animation success never implies a
    /// running application.
    pub fn begin_launch(&mut self, now: f64, id: u32, confirmed: bool) {
        let launch_enabled = self.tuning.launch_enabled;
        let launch_preset = self.tuning.launch_preset;
        let item = self.ensure_state_mut(id);
        let press_scale = item.press.sample_scale(now);
        if launch_enabled {
            item.press.hand_over_to_launch();
        }
        item.launch.begin(
            now,
            launch_preset,
            launch_enabled,
            press_scale,
            0.0,
            confirmed,
        );
    }

    /// Cancels displacement without resynchronizing the visible item list.
    pub fn clear_drag_preview(&mut self) {
        self.drag_active = false;
        for state in &mut self.item_states {
            state.drag_offset_x.set_target(0.0);
            if !self.tuning.enabled {
                state.drag_offset_x.settle();
            }
        }
    }

    /// Sets or clears live drag-reorder displacement targets for all items.
    ///
    /// `drag` is `Some((from_index, insertion_index, removing))` when an active
    /// drag is underway, or `None` once released/cancelled.
    pub fn set_drag(
        &mut self,
        items: &[DockItem],
        geometry: &DockGeometry,
        metrics: &Metrics,
        drag: Option<(usize, usize, bool)>,
    ) {
        let _ = self.set_drag_preview(items, geometry, metrics, drag);
    }

    /// Updates displacement targets and returns the marker from the same
    /// layout calculation so drawing the preview needs no second pass.
    #[must_use]
    pub fn set_drag_preview(
        &mut self,
        items: &[DockItem],
        geometry: &DockGeometry,
        metrics: &Metrics,
        drag: Option<(usize, usize, bool)>,
    ) -> Option<f32> {
        self.sync_items(items);
        let Some((from, insertion, removing)) = drag else {
            self.clear_drag_preview();
            return None;
        };
        self.drag_active = true;
        let (targets, insertion_x) =
            drag_preview_slot_centers(items, geometry, metrics, from, insertion, removing);
        let rest_centers = geometry.slot_centers_slice();
        for (index, state) in self.item_states.iter_mut().enumerate().take(items.len()) {
            let target_dx = if index == from {
                0.0
            } else {
                targets.get(index).copied().unwrap_or(0.0)
                    - rest_centers.get(index).copied().unwrap_or(0.0)
            };
            state.drag_offset_x.set_target(target_dx);
            if !self.tuning.enabled {
                state.drag_offset_x.settle();
            }
        }
        insertion_x
    }

    /// Preserves each item's visual horizontal position across a `MoveItem`
    /// reorder so the icons glide smoothly to their new resting slots with zero
    /// 1-frame snap.
    #[cfg(test)]
    pub fn commit_drag_reorder(
        &mut self,
        old_items: &[DockItem],
        new_items: &[DockItem],
        old_geometry: &DockGeometry,
        new_geometry: &DockGeometry,
        dragged_id: u32,
        dropped_center_x: Option<f32>,
    ) {
        self.commit_drag_positions(
            old_items
                .iter()
                .map(|item| item.id)
                .zip(old_geometry.slot_centers_slice().iter().copied()),
            new_items,
            new_geometry,
            dragged_id,
            dropped_center_x,
        );
    }

    /// Preserves positions using pre-move IDs and slot centers, avoiding a
    /// full copy of the configuration during an in-place reorder.
    pub fn commit_drag_positions(
        &mut self,
        old_positions: impl IntoIterator<Item = (u32, f32)>,
        new_items: &[DockItem],
        new_geometry: &DockGeometry,
        dragged_id: u32,
        dropped_center_x: Option<f32>,
    ) {
        self.sync_items(new_items);
        let new_centers = new_geometry.slot_centers_slice();
        let mut world_x_by_id = HashMap::with_capacity(new_items.len());
        for (id, old_center) in old_positions {
            let dx = self
                .state_ref(id)
                .map_or(0.0, |state| state.drag_offset_x.value);
            world_x_by_id.insert(id, old_center + dx);
        }
        if let Some(x) = dropped_center_x {
            world_x_by_id.insert(dragged_id, x);
        }

        for (new_index, item) in new_items.iter().enumerate() {
            let Some(state) = self.item_states.get_mut(new_index) else {
                continue;
            };
            let Some(&new_center) = new_centers.get(new_index) else {
                state.drag_offset_x.set_target(0.0);
                state.drag_offset_x.settle();
                continue;
            };
            if self.tuning.enabled
                && let Some(&world_x) = world_x_by_id.get(&item.id)
            {
                state.drag_offset_x.value = world_x - new_center;
                state.drag_offset_x.velocity = 0.0;
                state.drag_offset_x.set_target(0.0);
            } else {
                state.drag_offset_x.set_target(0.0);
                state.drag_offset_x.settle();
            }
        }
    }

    /// Launch failed: clear waiting, ease back and keep status truthful.
    pub fn launch_failed(&mut self, now: f64, id: u32, metrics: &Metrics) {
        if let Some(item) = self.state_mut(id) {
            item.launch.fail(now, metrics);
        }
    }

    /// Window tracker confirmed a visible window for `id`.
    pub fn window_detected(&mut self, id: u32) {
        if let Some(item) = self.state_mut(id) {
            item.launch.window_detected();
        }
    }

    /// All known windows for `id` disappeared.
    pub fn window_closed(&mut self, id: u32) {
        if let Some(item) = self.state_mut(id) {
            item.launch.window_closed();
        }
    }

    /// Advances every channel and returns the frame snapshot.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        now: f64,
        dt: f32,
        items: &[DockItem],
        geometry: &DockGeometry,
        metrics: &Metrics,
        running: &BTreeSet<u32>,
    ) -> MotionSnapshot {
        self.update_reusing(
            now,
            dt,
            items,
            geometry,
            metrics,
            running,
            MotionSnapshot::default(),
        )
    }

    /// Advances all channels, overwriting a previous snapshot while keeping its allocations.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn update_reusing(
        &mut self,
        now: f64,
        dt: f32,
        items: &[DockItem],
        geometry: &DockGeometry,
        metrics: &Metrics,
        running: &BTreeSet<u32>,
        mut snapshot: MotionSnapshot,
    ) -> MotionSnapshot {
        snapshot.hover.clear();
        snapshot.layout_scales.clear();
        snapshot.icons.clear();
        snapshot.icons.reserve(items.len());
        self.sync_items(items);
        if self.hovered.is_some_and(|index| index >= items.len()) {
            self.hovered = None;
            self.wave.leave(now);
        }
        if !self.tuning.enabled {
            return self.neutral_snapshot(now, items, metrics, running, snapshot);
        }
        let dt = dt.clamp(0.0, MAX_FRAME_DT);
        let count = items.len();
        snapshot.hover.reserve(count);
        snapshot.layout_scales.reserve(count);
        let hovered = if self.drag_active { None } else { self.hovered };
        let held = self.hover_track.held();
        let wave_preset = !held && self.tuning.hover_preset == HoverPreset::Wave;
        if !held {
            self.update_hover_targets(items, hovered, geometry, metrics);
        }
        if wave_preset {
            self.wave
                .sync_weights(hovered, count, self.tuning.range_slots);
        }

        let cursor = self.cursor;

        // Glide Zoom is the Apple-style continuous lateral-stretch field.
        // It uses a shared focus, overall enter/exit progress, and static
        // edge-compensated anchors; other presets keep FixedCapsule reflow.
        let classic = self.tuning.hover_preset == HoverPreset::GlideZoom;
        snapshot.layout_mode = if classic {
            LayoutMode::Stretch
        } else {
            LayoutMode::FixedCapsule
        };
        if classic && !held {
            let settings = MagnificationSettings::classic_scaled(
                self.tuning.max_scale,
                metrics.range_slots * (metrics.icon + metrics.gap),
                self.tuning.time_scale,
            );
            let max_dock = geometry.max_stretched_dock(metrics);
            let pad_x = 8.0 * metrics.scale;
            let classic_top = geometry.dock_base.top()
                - (self.tuning.max_scale - 1.0).max(0.0) * metrics.icon
                - metrics.icon * 0.5;
            let classic_in_band = cursor.is_some_and(|point| {
                point.x.is_finite()
                    && point.y.is_finite()
                    && point.x >= max_dock.left() - pad_x
                    && point.x <= max_dock.right() + pad_x
                    && point.y >= classic_top
                    && point.y <= geometry.window.height
            });
            let cursor_x = if self.tuning.hover_enabled && classic_in_band && !self.drag_active {
                cursor.map(|point| point.x)
            } else {
                None
            };
            self.magnification
                .update_for_geometry(dt, cursor_x, geometry, metrics, &settings);
        } else {
            self.magnification.reset();
        }
        let classic_active = classic && self.magnification.is_active();
        let mut active = classic_active;
        let mut changed = self.magnification.last_changed();
        let mut any_launching = false;
        let mut next_deadline_s: Option<f32> = None;
        for (item, state) in items.iter().zip(&mut self.item_states) {
            if !held {
                let out = state.advance_hover(dt, &self.tuning, item.kind == ItemKind::Separator);
                active |= out.active;
                changed |= out.changed;
            }
            let out = state.drag_offset_x.step_outcome(dt, 560.0, 0.86);
            active |= out.active;
            changed |= out.changed;
            let launch_transitioned = state.launch.advance(now, running.contains(&item.id));
            changed |= launch_transitioned;
            if !self.tuning.launch_enabled {
                let prev_phase = state.launch.phase();
                state.launch.skip_animation(now);
                if state.launch.phase() != prev_phase {
                    changed = true;
                }
            }
            if state.launch.phase() == LaunchPhase::Waiting
                && (self.tuning.reduced || !self.tuning.show_running_indicator)
            {
                if let Some(rem) = state.launch.waiting_remaining(now) {
                    next_deadline_s = Some(next_deadline_s.map_or(rem, |prev| prev.min(rem)));
                }
            } else if state.launch.is_active() {
                active = true;
                changed = true;
                any_launching |= state.launch.phase() == LaunchPhase::Running;
            }
        }
        let wave_active = self.tuning.hover_enabled && wave_preset;
        if wave_active {
            self.wave.sample_into(
                now,
                self.tuning.max_scale,
                self.tuning.time_scale,
                count,
                &mut self.wave_scales_scratch,
            );
        }

        if wave_preset {
            let wave_running = self.wave.is_active(now, self.tuning.time_scale);
            if wave_running {
                active = true;
            }
            if wave_active {
                if self.wave_scales_scratch != self.prev_wave_scales {
                    changed = true;
                    self.prev_wave_scales.clear();
                    self.prev_wave_scales
                        .extend_from_slice(&self.wave_scales_scratch);
                }
            } else if !self.prev_wave_scales.is_empty() {
                self.prev_wave_scales.clear();
                changed = true;
            }
            if !wave_running && self.was_wave_active {
                changed = true;
            }
            self.was_wave_active = wave_running;
        } else if self.was_wave_active {
            self.was_wave_active = false;
            self.prev_wave_scales.clear();
            changed = true;
        }
        if self.tuning.hover_preset == HoverPreset::Glow
            && self.tuning.hover_enabled
            && !self.tuning.reduced
            && hovered
                .and_then(|index| items.get(index))
                .is_some_and(|item| !matches!(item.kind, ItemKind::Separator | ItemKind::Widget))
        {
            active = true;
            changed = true;
        }

        let mut any_nudge = false;
        if any_launching {
            self.nudges_scratch.clear();
            self.nudges_scratch.resize(count, 0.0);
            for (index, state) in self.item_states.iter().enumerate().take(count) {
                let factor = state.launch.nudge_factor(now);
                if factor <= 0.0 {
                    continue;
                }
                any_nudge = true;
                let preset = state.launch.preset();
                for slot in 1..=2 {
                    let distance = nudge_distance(preset, slot) * factor * metrics.icon;
                    if index + slot < count {
                        self.nudges_scratch[index + slot] += distance;
                    }
                    if let Some(target) = index.checked_sub(slot) {
                        self.nudges_scratch[target] -= distance;
                    }
                }
            }
            if any_nudge {
                let nudge_limit = 0.05 * metrics.icon;
                for nudge in &mut self.nudges_scratch {
                    *nudge = nudge.clamp(-nudge_limit, nudge_limit);
                }
            }
        }

        let blend = self
            .hover_track
            .advance(now, self.tuning.hover_s, self.tuning.exit_s);
        active |= blend.is_some_and(|t| t < 1.0);
        changed |= blend.is_some();
        let classic_scales = if classic {
            Some(self.magnification.scales())
        } else {
            None
        };
        let max_offset_px = MAX_OFFSET_DIP * metrics.scale;
        for (index, (item, state)) in items.iter().zip(&self.item_states).enumerate() {
            let layout_scale = if item.kind == ItemKind::Separator {
                1.0
            } else if let Some(scales) = classic_scales {
                scales.get(index).copied().unwrap_or(1.0)
            } else {
                match self.tuning.hover_preset {
                    HoverPreset::GlideZoom | HoverPreset::FluidPress => state
                        .hover_scale
                        .value
                        .clamp(0.8, self.tuning.max_scale * 1.06),
                    HoverPreset::Wave if wave_active => {
                        self.wave_scales_scratch.get(index).copied().unwrap_or(1.0)
                    }
                    HoverPreset::Wave
                    | HoverPreset::Bounce
                    | HoverPreset::Glow
                    | HoverPreset::Perspective => 1.0,
                }
            };
            let press_frame = state.press.frame(now, metrics);
            active |= press_frame.active;
            changed |= press_frame.active;
            let launch_frame = state.launch.frame(now, metrics);
            let press_active = state.press.holds_status(&press_frame);
            let status = status_frame(&state.launch, press_active, self.tuning.reduced, now);
            let breathing = if self.tuning.hover_preset == HoverPreset::Glow
                && hovered == Some(index)
                && !self.tuning.reduced
            {
                glow_breathing(((now - self.glow_started).max(0.0) % 2.4) as f32)
            } else {
                1.0
            };
            let pose = self.hover_track.sample(
                index,
                HoverPose {
                    id: item.id,
                    scale: layout_scale,
                    lift: state.hover_lift.value,
                    tilt_x: state.tilt_x.value,
                    tilt_y: state.tilt_y.value,
                    glow: (state.glow.value * breathing).clamp(0.0, 1.0),
                },
                blend,
            );
            snapshot.hover.push(pose);
            snapshot.layout_scales.push(pose.scale);
            snapshot.icons.push(compose(ComposeInput {
                hover_lift: pose.lift,
                tilt_x: pose.tilt_x,
                tilt_y: pose.tilt_y,
                hover_glow: pose.glow,
                neighbour_nudge: if !any_nudge || item.kind == ItemKind::Separator {
                    0.0
                } else {
                    self.nudges_scratch[index]
                },
                drag_offset_x: state.drag_offset_x.value,
                press: press_frame,
                launch: launch_frame,
                status,
                max_offset_px,
            }));
        }
        snapshot.active = active;
        snapshot.changed = changed || (self.had_active_channel && !active);
        snapshot.next_deadline_s = next_deadline_s;
        self.had_active_channel = active;
        snapshot
    }

    fn reset_hover_channels(&mut self) {
        self.wave.reset();
        self.was_wave_active = false;
        self.prev_wave_scales.clear();
        self.magnification.reset();
        for item in &mut self.item_states {
            item.clear_hover();
        }
    }

    /// Snaps input channels to rest without discarding an in-flight launch.
    fn settle_all(&mut self) {
        self.hover_track.clear();
        self.reset_hover_channels();
        for item in &mut self.item_states {
            item.drag_offset_x = Spring::new(0.0);
            item.press.reset();
        }
    }

    fn neutral_snapshot(
        &mut self,
        now: f64,
        items: &[DockItem],
        metrics: &Metrics,
        running: &BTreeSet<u32>,
        mut snapshot: MotionSnapshot,
    ) -> MotionSnapshot {
        self.magnification.reset();
        let mut changed = self.magnification.last_changed() || self.had_active_channel;
        self.had_active_channel = false;
        snapshot.layout_scales.resize(items.len(), 1.0);
        let mut next_deadline_s: Option<f32> = None;
        for (item, state) in items.iter().zip(&mut self.item_states) {
            changed |= state.launch.advance(now, running.contains(&item.id));
            let prev_phase = state.launch.phase();
            state.launch.skip_animation(now);
            if state.launch.phase() != prev_phase {
                changed = true;
            }
            if state.launch.phase() == LaunchPhase::Waiting {
                // Report the remaining wait timeout as a one-shot deadline so
                // reduced-motion mode renders at 0 FPS instead of running a 12 s loop.
                if let Some(rem) = state.launch.waiting_remaining(now) {
                    next_deadline_s = Some(next_deadline_s.map_or(rem, |prev| prev.min(rem)));
                }
            }
            let launch_frame = state.launch.frame(now, metrics);
            let status = status_frame(&state.launch, false, true, now);
            snapshot.icons.push(compose(ComposeInput {
                hover_lift: 0.0,
                tilt_x: 0.0,
                tilt_y: 0.0,
                hover_glow: 0.0,
                neighbour_nudge: 0.0,
                drag_offset_x: state.drag_offset_x.value,
                press: PressFrame::default(),
                launch: launch_frame,
                status,
                max_offset_px: MAX_OFFSET_DIP * metrics.scale,
            }));
        }
        snapshot.layout_mode = LayoutMode::Stretch;
        snapshot.active = false;
        snapshot.changed = changed;
        snapshot.next_deadline_s = next_deadline_s;
        snapshot
    }

    fn sync_items(&mut self, items: &[DockItem]) {
        if self.item_ids.len() == items.len()
            && self
                .item_ids
                .iter()
                .zip(items)
                .all(|(&id, item)| id == item.id)
        {
            return;
        }
        self.hover_track.clear();
        let mut old_states: Vec<Option<ItemMotion>> =
            self.item_states.drain(..).map(Some).collect();
        let mut new_ids = Vec::with_capacity(items.len());
        let mut new_states = Vec::with_capacity(items.len());
        let mut new_index = HashMap::with_capacity(items.len());
        for item in items {
            let state = self
                .item_index
                .get(&item.id)
                .and_then(|&idx| old_states.get_mut(idx))
                .and_then(Option::take)
                .unwrap_or_default();
            let next = new_states.len();
            new_ids.push(item.id);
            new_states.push(state);
            new_index.insert(item.id, next);
        }
        self.item_ids = new_ids;
        self.item_states = new_states;
        self.item_index = new_index;
    }

    fn update_hover_targets(
        &mut self,
        items: &[DockItem],
        hovered: Option<usize>,
        geometry: &DockGeometry,
        metrics: &Metrics,
    ) {
        if !self.tuning.hover_enabled {
            self.wave.reset();
            for state in self.item_states.iter_mut().take(items.len()) {
                state.hover_scale.set_target(1.0);
                state.hover_lift.set_target(0.0);
                state.tilt_x.set_target(0.0);
                state.tilt_y.set_target(0.0);
                state.glow.set_target(0.0);
            }
            return;
        }
        let perspective_cursor =
            if self.tuning.hover_preset == HoverPreset::Perspective && hovered.is_some() {
                self.cursor
                    .filter(|&point| pointer_in_band(point, geometry, metrics))
            } else {
                None
            };
        let centers = geometry.slot_centers_slice();
        let perspective_range = metrics.range_slots.max(0.5) * (metrics.icon + metrics.gap);
        let perspective_center_y = geometry.content_base.center().y;
        let perspective_extent = (metrics.icon * 0.9).max(1.0);
        let fluid_scale = fluid_hover_scale(self.tuning.max_scale);
        let lift = bounce_lift(metrics, self.tuning.max_scale);

        for (index, (item, state)) in items.iter().zip(&mut self.item_states).enumerate() {
            // Every preset writes all five channels so switching presets cannot
            // leave a stale Bounce lift or Perspective tilt behind.
            state.hover_lift.set_target(0.0);
            state.tilt_x.set_target(0.0);
            state.tilt_y.set_target(0.0);
            state.glow.set_target(0.0);
            match self.tuning.hover_preset {
                HoverPreset::GlideZoom | HoverPreset::Wave => {
                    // Both presets compute layout scales outside the hover springs.
                    state.hover_scale.set_target(1.0);
                }
                HoverPreset::FluidPress => {
                    let target = if hovered == Some(index) {
                        fluid_scale
                    } else {
                        1.0
                    };
                    state.hover_scale.set_target(target);
                }
                HoverPreset::Bounce => {
                    state.hover_scale.set_target(1.0);
                    state
                        .hover_lift
                        .set_target(if hovered == Some(index) { lift } else { 0.0 });
                }
                HoverPreset::Glow => {
                    state.hover_scale.set_target(1.0);
                    let target = if hovered == Some(index)
                        && !matches!(item.kind, ItemKind::Separator | ItemKind::Widget)
                    {
                        1.0
                    } else {
                        0.0
                    };
                    state.glow.set_target(target);
                }
                HoverPreset::Perspective => {
                    state.hover_scale.set_target(1.0);
                    if let Some(point) = perspective_cursor
                        && let Some(&center_x) = centers.get(index)
                    {
                        let (tilt_y, tilt_x) = perspective_target_at(
                            point,
                            center_x,
                            perspective_center_y,
                            perspective_range,
                            perspective_extent,
                        );
                        state.tilt_x.set_target(tilt_x);
                        state.tilt_y.set_target(tilt_y);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{DockGeometry, Metrics};
    use crate::models::{Appearance, Behavior, DockItem, MotionConfig};

    fn items(count: usize) -> Vec<DockItem> {
        (0..count)
            .map(|index| {
                DockItem::application(
                    index as u32 + 1,
                    format!("App {index}"),
                    format!("C:\\Apps\\app{index}.exe"),
                )
            })
            .collect()
    }

    fn metrics() -> Metrics {
        Metrics::new(
            &Appearance::default(),
            &Behavior::default(),
            &MotionConfig::default(),
            1.0,
        )
    }

    fn tuning(hover: HoverPreset, launch: LaunchPreset) -> MotionTuning {
        let behavior = Behavior::default();
        let motion = MotionConfig {
            hover_preset: hover,
            launch_preset: launch,
            ..MotionConfig::default()
        };
        MotionTuning::new(&behavior, &motion, true)
    }

    fn engine(hover: HoverPreset, launch: LaunchPreset) -> MotionEngine {
        MotionEngine::new(tuning(hover, launch))
    }

    #[test]
    fn reused_snapshot_matches_fresh_output_across_resizes_and_motion_changes() {
        let items = items(8);
        let metrics = metrics();
        let enabled = tuning(HoverPreset::Bounce, LaunchPreset::GlideLaunch);
        let mut engine = MotionEngine::new(enabled);
        let mut snapshot = MotionSnapshot::default();
        let running = BTreeSet::new();
        engine.pointer_down(0.0, items[0].id);
        for (step, count) in [8, 3, 5, 0, 7].into_iter().enumerate() {
            let now = step as f64 * 0.04;
            let geometry = DockGeometry::new(count, &metrics);
            if step == 1 {
                engine.apply_config(MotionTuning::disabled(), now);
                engine.begin_launch(now, items[1].id, false);
            } else if step == 2 {
                engine.apply_config(enabled, now);
            }
            let visible = &items[..count];
            let expected = engine
                .clone()
                .update(now, 0.02, visible, &geometry, &metrics, &running);
            snapshot =
                engine.update_reusing(now, 0.02, visible, &geometry, &metrics, &running, snapshot);
            assert_eq!(snapshot, expected, "step {step}");
        }
    }

    #[test]
    fn menu_pins_only_presented_hover_and_blends_back_for_every_preset() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let cursor = Point::new(
            geometry.slot_centers()[2] + 3.0,
            geometry.content_base.center().y - 4.0,
        );
        let running = BTreeSet::new();
        for preset in HoverPreset::ALL {
            let mut engine = engine(preset, LaunchPreset::GlideLaunch);
            let tick = |engine: &mut MotionEngine, now| {
                engine.update(now, 1.0 / 60.0, &items, &geometry, &metrics, &running)
            };
            engine.set_pointer(0.0, Some(cursor), Some(2));
            let shown = tick(&mut engine, 0.070);
            engine.mark_presented(&shown);
            assert!(
                shown.layout_scales.iter().any(|s| *s != 1.0)
                    || shown
                        .icons
                        .iter()
                        .any(|icon| *icon != IconMotion::default()),
                "{preset:?}"
            );
            // The following computed frame did not make it to the screen.
            let _ = tick(&mut engine, 0.095);
            engine.hold_hover(items[2].id);
            engine.set_pointer(0.100, None, None);
            for time in [0.11, 0.7, 4.0] {
                let held = tick(&mut engine, time);
                assert_eq!(held.layout_scales, shown.layout_scales, "{preset:?}");
                assert_eq!(held.icons, shown.icons, "{preset:?}");
                assert!(!held.active, "{preset:?}");
                engine.mark_presented(&held);
            }
            engine.release_hover(4.0);
            let first = tick(&mut engine, 4.0);
            assert_eq!(first.layout_scales, shown.layout_scales);
            assert_eq!(first.icons, shown.icons);
            assert!(first.active);
            let settled = tick(&mut engine, 5.0);
            assert!(settled.changed && !settled.active);
            assert!(settled.layout_scales.iter().all(|s| *s == 1.0));
            assert!(
                settled
                    .icons
                    .iter()
                    .all(|icon| *icon == IconMotion::default())
            );
            assert!(!tick(&mut engine, 5.1).changed);
        }
    }

    #[test]
    fn menu_switch_blends_from_the_last_visible_pose_without_restarting() {
        let items = items(7);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let points = |slot: usize| {
            Point::new(
                geometry.slot_centers_slice()[slot] + 2.0,
                geometry.content_base.center().y - 4.0,
            )
        };
        let running = BTreeSet::new();
        let tick = |engine: &mut MotionEngine, now| {
            engine.update(now, 0.016, &items, &geometry, &metrics, &running)
        };
        for preset in HoverPreset::ALL {
            let mut engine = engine(preset, LaunchPreset::GlideLaunch);
            engine.set_pointer(0.0, Some(points(0)), Some(0));
            let initial = tick(&mut engine, 0.080);
            engine.mark_presented(&initial);
            engine.hold_hover(items[0].id);
            engine.retarget_hover(0.2, items[6].id, points(6), &items, &geometry, &metrics);
            let start = tick(&mut engine, 0.2);
            assert_eq!(start.hover, initial.hover);
            let middle = tick(&mut engine, 0.29);
            assert!(middle.active);
            assert_ne!(middle.hover, initial.hover, "{preset:?}");
            if preset == HoverPreset::GlideZoom {
                assert!(middle.layout_scales[0] > 1.0 && middle.layout_scales[6] > 1.0);
            }
            engine.mark_presented(&middle);
            let _dropped = tick(&mut engine, 0.32);
            engine.retarget_hover(0.33, items[3].id, points(3), &items, &geometry, &metrics);
            engine.set_pointer(0.33, None, None);
            assert_eq!(tick(&mut engine, 0.33).hover, middle.hover);
            let settled = tick(&mut engine, 0.8);
            assert!(!settled.active && settled.changed);
            assert!(
                settled.layout_scales[3] > 1.0 || settled.icons[3] != IconMotion::default(),
                "{preset:?}"
            );
            engine.mark_presented(&settled);
            let idle = tick(&mut engine, 1.0);
            assert_eq!(idle.hover, settled.hover);
            assert!(!idle.active && !idle.changed);
        }
    }

    #[test]
    fn menu_preserves_launch_and_drops_stale_hover_on_remove_hide_or_reduced_motion() {
        let items = items(4);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let cursor = Point::new(geometry.slot_centers()[1], geometry.content_base.center().y);
        let running = BTreeSet::new();
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        engine.set_pointer(0.0, Some(cursor), Some(1));
        let shown = engine.update(0.1, 0.03, &items, &geometry, &metrics, &running);
        engine.mark_presented(&shown);
        engine.hold_hover(items[1].id);
        engine.begin_launch(0.2, items[0].id, true);
        let launch = engine.update(0.27, 0.03, &items, &geometry, &metrics, &running);
        assert!(launch.active);
        assert_ne!(launch.icons[0], shown.icons[0]);
        assert_eq!(launch.layout_scales, shown.layout_scales);
        let mut hidden = engine.clone();
        hidden.clear_interactions();
        assert!(!hidden.hover_track.held());
        let mut reduced = engine.clone();
        reduced.apply_config(MotionTuning::disabled(), 0.3);
        assert!(!reduced.hover_track.held());
        let removed = &items[2..];
        let new_geo = DockGeometry::new(removed.len(), &metrics);
        let next = engine.update(0.3, 0.03, removed, &new_geo, &metrics, &running);
        assert_eq!(next.layout_scales, vec![1.0; removed.len()]);
        assert!(!engine.hover_track.held());
    }

    #[test]
    fn glide_zoom_peaks_at_the_hovered_icon() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let now = 0.0;
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        engine.set_pointer(now, Some(cursor), Some(2));
        let mut snapshot = engine.update(now, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        for frame in 0..40 {
            let now = frame as f64 / 60.0;
            snapshot = engine.update(
                now,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        assert!(
            snapshot.layout_scales[2] > 1.30,
            "{:?}",
            snapshot.layout_scales
        );
        assert!(snapshot.layout_scales[1] < snapshot.layout_scales[2]);
        assert!(snapshot.layout_scales[0] < snapshot.layout_scales[1]);
    }

    #[test]
    fn released_click_accents_finish_after_pointer_leave_with_launch_disabled() {
        let items = items(1);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let id = items[0].id;
        for (hover, launch, last_accent_sample, rest_sample) in [
            (HoverPreset::Bounce, LaunchPreset::TripleBounce, 0.38, 0.521),
            (HoverPreset::Glow, LaunchPreset::RippleLaunch, 0.41, 0.421),
        ] {
            let mut tuning = tuning(hover, launch);
            tuning.launch_enabled = false;
            let mut engine = MotionEngine::new(tuning);
            engine.pointer_down(0.0, id);
            engine.pointer_up(0.08, id);
            engine.begin_launch(0.08, id, true);
            engine.cancel_all_presses(0.1);
            engine.set_pointer(0.1, None, None);
            let running = BTreeSet::from([id]);
            let before_end = engine.update(
                0.08 + last_accent_sample,
                0.0,
                &items,
                &geometry,
                &metrics,
                &running,
            );
            assert!(before_end.active && before_end.changed);
            match hover {
                HoverPreset::Bounce => assert!(before_end.icons[0].offset_y < -0.5),
                HoverPreset::Glow => assert!(before_end.icons[0].ripple.is_some()),
                _ => unreachable!(),
            }
            let final_frame = engine.update(
                0.08 + rest_sample,
                0.0,
                &items,
                &geometry,
                &metrics,
                &running,
            );
            assert!(!final_frame.active && final_frame.changed);
            assert_eq!(final_frame.icons[0].offset_y, 0.0);
            assert!(final_frame.icons[0].ripple.is_none());
            let idle = engine.update(1.0, 0.0, &items, &geometry, &metrics, &running);
            assert!(!idle.active && !idle.changed);
        }
    }

    #[test]
    fn launch_continues_when_hover_leaves() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        let mut now = 0.0;
        engine.set_pointer(now, Some(cursor), Some(2));
        for _ in 0..20 {
            now += 1.0 / 60.0;
            engine.update(
                now,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        engine.begin_launch(now, items[2].id, false);
        engine.set_pointer(now, None, None);
        let mut saw_launch_scale = false;
        for _ in 0..24 {
            now += 1.0 / 60.0;
            let snapshot = engine.update(
                now,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
            if snapshot.icons[2].scale > 1.04 {
                saw_launch_scale = true;
            }
        }
        assert!(saw_launch_scale, "launch was cancelled by the hover exit");
    }

    #[test]
    fn launch_end_waits_then_window_confirmation_reveals_running_dot() {
        let items = items(3);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let mut now = 0.0;
        engine.begin_launch(now, items[0].id, false);
        for _ in 0..24 {
            now += 1.0 / 60.0;
            engine.update(
                now,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        let snapshot = engine.update(now, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        assert!(snapshot.icons[0].waiting_opacity.is_some());
        assert!(!snapshot.active || snapshot.icons[0].waiting_opacity.is_some());
        engine.window_detected(items[0].id);
        let snapshot = engine.update(
            now + 0.016,
            0.0,
            &items,
            &geometry,
            &metrics,
            &BTreeSet::new(),
        );
        assert!(snapshot.icons[0].waiting_opacity.is_none());
        assert!(snapshot.icons[0].running_dot_allowed);
    }

    #[test]
    fn reduced_motion_returns_neutral_frames() {
        let items = items(3);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let motion = MotionConfig::default();
        let tuning = MotionTuning::new(&Behavior::default(), &motion, false);
        let mut engine = MotionEngine::new(tuning);
        let cursor = Point::new(geometry.slot_centers()[1], geometry.content_base.center().y);
        engine.set_pointer(0.0, Some(cursor), Some(1));
        let snapshot = engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        assert!(!snapshot.active);
        assert!(
            snapshot
                .icons
                .iter()
                .all(|icon| (icon.scale - 1.0).abs() < 0.001)
        );
        assert!(
            snapshot
                .layout_scales
                .iter()
                .all(|scale| (scale - 1.0).abs() < 0.001)
        );
        engine.begin_launch(0.0, items[1].id, false);
        let snapshot = engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        assert_eq!(snapshot.icons[1].waiting_opacity, Some(0.75));
    }

    #[test]
    fn press_and_launch_scales_multiply() {
        let items = items(3);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        engine.pointer_down(0.0, items[0].id);
        engine.update(
            0.075,
            1.0 / 60.0,
            &items,
            &geometry,
            &metrics,
            &BTreeSet::new(),
        );
        engine.pointer_up(0.075, items[0].id);
        let pressed = engine
            .update(0.075, 0.0, &items, &geometry, &metrics, &BTreeSet::new())
            .icons[0]
            .scale;
        assert!((pressed - 0.94).abs() < 0.02, "{pressed}");
        engine.begin_launch(0.075, items[0].id, false);
        let launched = engine
            .update(
                0.175,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            )
            .icons[0]
            .scale;
        assert!(launched > 1.1, "{launched}");
    }

    #[test]
    fn classic_magnification_does_not_jump_on_fast_pointer_moves() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let mut now = 0.0;
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        engine.set_pointer(now, Some(cursor), Some(2));
        for _ in 0..90 {
            now += 1.0 / 60.0;
            engine.update(
                now,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        let before = engine
            .update(now, 0.0, &items, &geometry, &metrics, &BTreeSet::new())
            .layout_scales[2];
        let far = Point::new(geometry.slot_centers()[0] - 400.0, cursor.y);
        engine.set_pointer(now, Some(far), Some(0));
        now += 1.0 / 60.0;
        let after = engine
            .update(
                now,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            )
            .layout_scales[2];
        assert!(before > 1.60);
        assert!(after > 1.0 && after < before, "{before} -> {after}");
        assert!(after <= 1.6501);
    }

    #[test]
    fn separator_is_not_animated_by_hover_presets() {
        let mut items = items(3);
        items[1] = DockItem::separator(2);
        let metrics = metrics();
        let geometry = DockGeometry::with_items(&items, &metrics);
        let cursor = Point::new(geometry.slot_centers()[1], geometry.content_base.center().y);
        for preset in [HoverPreset::Bounce, HoverPreset::GlideZoom] {
            let mut engine = engine(preset, LaunchPreset::GlideLaunch);
            engine.set_pointer(0.0, Some(cursor), Some(1));
            let snapshot = engine.update(
                0.2,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
            assert!((snapshot.layout_scales[1] - 1.0).abs() < 0.001);
            assert!(snapshot.icons[1].offset_y.abs() < 0.001);
        }
    }

    #[test]
    fn wave_preset_staggers_neighbours() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::Wave, LaunchPreset::GlideLaunch);
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        engine.set_pointer(0.0, Some(cursor), Some(2));
        let early = engine.update(0.060, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        let later = engine.update(0.200, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        assert!(early.layout_scales[2] > early.layout_scales[0]);
        assert!(later.layout_scales[1] > early.layout_scales[1]);
    }

    /// Separators settle every hover channel, so after the pointer leaves the only
    /// thing that can still demand frames is a channel that should not have run.
    #[test]
    fn wave_timer_only_runs_for_the_wave_preset() {
        let items: Vec<DockItem> = (1..=4).map(DockItem::separator).collect();
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let cursor = Point::new(geometry.slot_centers()[1], geometry.content_base.center().y);
        let empty = BTreeSet::new();

        for hover in [HoverPreset::Wave, HoverPreset::Bounce] {
            let mut engine = engine(hover, LaunchPreset::GlideLaunch);
            engine.set_pointer(0.0, Some(cursor), Some(1));
            engine.update(0.05, 0.05, &items, &geometry, &metrics, &empty);
            engine.set_pointer(0.10, None, None);
            // Past the 140 ms exit envelope, inside the wave decay window.
            let after_leave = engine.update(0.30, 0.2, &items, &geometry, &metrics, &empty);
            let wave_still_decaying = hover == HoverPreset::Wave;
            assert_eq!(
                after_leave.active,
                wave_still_decaying,
                "{hover:?} must {} hold frames once the pointer is gone",
                if wave_still_decaying { "still" } else { "not" }
            );
        }
    }

    #[test]
    fn bounce_lifts_without_changing_layout() {
        let items = items(3);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::Bounce, LaunchPreset::GlideLaunch);
        let cursor = Point::new(geometry.slot_centers()[1], geometry.content_base.center().y);
        engine.set_pointer(0.0, Some(cursor), Some(1));
        let mut snapshot = engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        for frame in 0..20 {
            snapshot = engine.update(
                frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        assert!(snapshot.icons[1].offset_y < -1.0);
        assert!((snapshot.layout_scales[1] - 1.0).abs() < 0.001);
    }

    #[test]
    fn glow_and_perspective_populate_their_channels() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);

        let mut glow = engine(HoverPreset::Glow, LaunchPreset::GlideLaunch);
        glow.set_pointer(0.0, Some(cursor), Some(2));
        let mut snapshot = glow.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        for frame in 0..20 {
            snapshot = glow.update(
                frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        assert!(snapshot.icons[2].glow > 0.8);

        let mut perspective = engine(HoverPreset::Perspective, LaunchPreset::GlideLaunch);
        perspective.set_pointer(0.0, Some(cursor), Some(2));
        let mut snapshot =
            perspective.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        for frame in 0..20 {
            snapshot = perspective.update(
                frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        assert!(snapshot.icons[2].tilt_y_deg.abs() <= 5.0);
        assert!(
            snapshot
                .icons
                .iter()
                .any(|icon| icon.tilt_y_deg.abs() > 0.1)
        );
    }

    #[test]
    fn frame_rate_does_not_change_elapsed_state() {
        let items = items(3);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut sixty = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let mut high = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let cursor = Point::new(geometry.slot_centers()[1], geometry.content_base.center().y);
        sixty.set_pointer(0.0, Some(cursor), Some(1));
        high.set_pointer(0.0, Some(cursor), Some(1));
        let mut now = 0.0;
        for _ in 0..10 {
            now += 1.0 / 60.0;
            sixty.update(
                now,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        let mut high_now = 0.0;
        for _ in 0..24 {
            high_now += 1.0 / 144.0;
            high.update(
                high_now,
                1.0 / 144.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        let a = sixty
            .update(0.2, 0.0, &items, &geometry, &metrics, &BTreeSet::new())
            .layout_scales[1];
        let b = high
            .update(0.2, 0.0, &items, &geometry, &metrics, &BTreeSet::new())
            .layout_scales[1];
        assert!((a - b).abs() < 0.05, "{a} vs {b}");
    }

    #[test]
    fn disabled_configuration_settles_immediately() {
        let items = items(3);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let cursor = Point::new(geometry.slot_centers()[1], geometry.content_base.center().y);
        engine.set_pointer(0.0, Some(cursor), Some(1));
        engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        engine.apply_config(MotionTuning::disabled(), 0.1);
        let snapshot = engine.update(0.1, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        assert!(!snapshot.active);
        assert!(
            snapshot
                .layout_scales
                .iter()
                .all(|scale| (scale - 1.0).abs() < 0.001)
        );
    }

    #[test]
    fn magnification_off_neutralizes_every_hover_preset() {
        let items = items(4);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        for preset in HoverPreset::ALL {
            let behavior = Behavior {
                magnification: false,
                ..Behavior::default()
            };
            let motion = MotionConfig {
                hover_preset: preset,
                ..MotionConfig::default()
            };
            let tuning = MotionTuning::new(&behavior, &motion, true);
            let mut engine = MotionEngine::new(tuning);
            engine.set_pointer(0.0, Some(cursor), Some(2));
            let mut snapshot =
                engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
            for frame in 0..20 {
                snapshot = engine.update(
                    frame as f64 / 60.0,
                    1.0 / 60.0,
                    &items,
                    &geometry,
                    &metrics,
                    &BTreeSet::new(),
                );
            }
            assert!(
                snapshot
                    .layout_scales
                    .iter()
                    .all(|scale| (scale - 1.0).abs() < 0.001),
                "{preset:?}"
            );
            assert!(snapshot.icons.iter().all(|icon| icon.offset_y.abs() < 0.01));
            assert!(snapshot.icons.iter().all(|icon| icon.glow < 0.01));
            assert!(
                snapshot
                    .icons
                    .iter()
                    .all(|icon| icon.tilt_x_deg.abs() < 0.01)
            );
        }
    }

    #[test]
    fn launching_uses_the_preset_captured_at_start() {
        let items = items(3);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        engine.begin_launch(0.0, items[0].id, true);
        engine.set_pointer(0.0, None, None);
        let at_100 = engine.update(0.100, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        assert!((at_100.icons[0].scale - 1.16).abs() < 0.02);
        let new_tuning = tuning(HoverPreset::GlideZoom, LaunchPreset::TripleBounce);
        engine.apply_config(new_tuning, 0.150);
        let at_200 = engine.update(0.200, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        // Glide Launch is at 1.04 at 210 ms; Triple Bounce would be 0.97.
        assert!(
            (at_200.icons[0].scale - 1.04).abs() < 0.03,
            "{}",
            at_200.icons[0].scale
        );
    }

    #[test]
    fn perspective_returns_to_flat_after_leave() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::Perspective, LaunchPreset::GlideLaunch);
        let cursor = Point::new(
            geometry.slot_centers()[2] - metrics.icon,
            geometry.content_base.center().y,
        );
        engine.set_pointer(0.0, Some(cursor), Some(2));
        for frame in 0..20 {
            engine.update(
                frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        engine.set_pointer(0.5, None, None);
        let mut snapshot = engine.update(0.5, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        for frame in 0..40 {
            snapshot = engine.update(
                0.5 + frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        assert!(
            snapshot
                .icons
                .iter()
                .all(|icon| icon.tilt_x_deg.abs() < 0.01 && icon.tilt_y_deg.abs() < 0.01)
        );
    }

    #[test]
    fn repeated_click_restarts_without_stacking() {
        let items = items(2);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        engine.begin_launch(0.0, items[0].id, true);
        let first = engine
            .update(0.100, 0.0, &items, &geometry, &metrics, &BTreeSet::new())
            .icons[0]
            .scale;
        engine.begin_launch(0.100, items[0].id, true);
        let restarted = engine
            .update(0.100, 0.0, &items, &geometry, &metrics, &BTreeSet::new())
            .icons[0]
            .scale;
        assert!(first > 1.1);
        assert!((restarted - 1.0).abs() < 0.02);
    }

    #[test]
    fn cancelled_drag_returns_neighbours_to_rest() {
        let items = items(4);
        let metrics = metrics();
        let geometry = DockGeometry::with_items(&items, &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        engine.set_drag(&items, &geometry, &metrics, Some((0, 2, false)));
        let mut snapshot = engine.update(0.04, 0.04, &items, &geometry, &metrics, &BTreeSet::new());
        assert_ne!(snapshot.icons[1].offset_x, 0.0);
        engine.clear_drag_preview();
        for i in 1..=120 {
            snapshot = engine.update(
                0.04 + f64::from(i) / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        assert!(snapshot.icons.iter().all(|icon| icon.offset_x == 0.0));
        assert!(!snapshot.active);
    }

    #[test]
    fn live_drag_shifts_neighbours_and_commits_without_snap() {
        let items = items(4);
        let metrics = metrics();
        let geometry = DockGeometry::with_items(&items, &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);

        engine.set_drag(&items, &geometry, &metrics, Some((0, 2, false)));
        let mut snapshot = engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        for frame in 1..=35 {
            snapshot = engine.update(
                frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        let step = geometry.slot_centers_slice()[1] - geometry.slot_centers_slice()[0];
        assert!((snapshot.icons[1].offset_x + step).abs() < 1.5);
        assert!((snapshot.icons[2].offset_x + step).abs() < 1.5);
        assert!(snapshot.icons[3].offset_x.abs() < 0.5);

        let mut reordered = items.clone();
        let moved = reordered.remove(0);
        reordered.insert(2, moved);
        let new_geometry = DockGeometry::with_items(&reordered, &metrics);
        let dropped_x = geometry.slot_centers_slice()[2] + 8.0;
        engine.commit_drag_reorder(
            &items,
            &reordered,
            &geometry,
            &new_geometry,
            items[0].id,
            Some(dropped_x),
        );
        let after_commit = engine.update(
            0.6,
            0.0,
            &reordered,
            &new_geometry,
            &metrics,
            &BTreeSet::new(),
        );
        assert!((after_commit.icons[2].offset_x - 8.0).abs() < 0.01);
        assert!(after_commit.icons[0].offset_x.abs() < 1.5);
    }

    #[test]
    fn invisible_waiting_dot_uses_deadline_without_disabling_other_motion() {
        let items = items(1);
        let metrics = metrics();
        let geometry = DockGeometry::new(1, &metrics);
        let behavior = Behavior {
            launch_animation: false,
            show_running_indicator: false,
            ..Default::default()
        };
        let mut tuning = MotionTuning::new(&behavior, &MotionConfig::default(), true);
        let mut engine = MotionEngine::new(tuning);
        engine.begin_launch(0.0, items[0].id, false);
        let empty = BTreeSet::new();
        let wait = engine.update(0.0, 0.0, &items, &geometry, &metrics, &empty);
        assert!(!wait.active);
        assert_eq!(wait.next_deadline_s, Some(12.0));
        tuning.show_running_indicator = true;
        engine.apply_config(tuning, 1.0);
        let visible = engine.update(1.0, 0.0, &items, &geometry, &metrics, &empty);
        assert!(visible.active);
        assert!(visible.next_deadline_s.is_none());
        tuning.show_running_indicator = false;
        engine.apply_config(tuning, 2.0);
        let hidden = engine.update(2.0, 0.0, &items, &geometry, &metrics, &empty);
        assert!(!hidden.active);
        assert_eq!(hidden.next_deadline_s, Some(10.0));
    }

    #[test]
    fn reduced_motion_waiting_uses_deadline_instead_of_active_loop() {
        let items = items(2);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let tuning = MotionTuning::new(&Behavior::default(), &MotionConfig::default(), false);
        let mut engine = MotionEngine::new(tuning);
        engine.begin_launch(1.0, items[0].id, false);

        let waiting = engine.update(1.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        assert!(!waiting.active);
        assert!(
            waiting
                .next_deadline_s
                .is_some_and(|rem| rem > 11.0 && rem <= 12.1)
        );
        assert_eq!(waiting.icons[0].waiting_opacity, Some(0.75));

        let expired = engine.update(13.1, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
        assert!(!expired.active);
        assert!(expired.changed);
        assert!(expired.next_deadline_s.is_none());
        assert!(expired.icons[0].waiting_opacity.is_none());
    }

    #[test]
    fn glow_stays_idle_on_separator_and_widget() {
        let items = vec![
            DockItem::separator(1),
            DockItem::widget(2, "Start", "start"),
            DockItem::application(3, "App".to_string(), "C:\\Apps\\app.exe".to_string()),
        ];
        let metrics = metrics();
        let geometry = DockGeometry::with_items(&items, &metrics);
        let mut engine = engine(HoverPreset::Glow, LaunchPreset::GlideLaunch);
        let empty = BTreeSet::new();

        for (index, expect_active) in [(0, false), (1, false), (2, true)] {
            let cursor = Point::new(
                geometry.slot_centers_slice()[index],
                geometry.content_base.center().y,
            );
            engine.set_pointer(0.0, Some(cursor), Some(index));
            let snapshot = engine.update(0.0, 0.0, &items, &geometry, &metrics, &empty);
            assert_eq!(snapshot.active, expect_active, "index={index}");
        }
    }

    #[test]
    fn final_settle_frame_reports_changed_true() {
        let items = items(1);
        let metrics = metrics();
        let geometry = DockGeometry::new(items.len(), &metrics);
        let id = items[0].id;
        let mut tuning = tuning(HoverPreset::Bounce, LaunchPreset::GlideLaunch);
        tuning.launch_enabled = false;
        let mut engine = MotionEngine::new(tuning);
        let running = BTreeSet::from([id]);

        engine.pointer_down(0.0, id);
        let active = engine.update(0.01, 0.01, &items, &geometry, &metrics, &running);
        assert!(active.active);
        let settled = engine.update(0.5, 0.016, &items, &geometry, &metrics, &running);
        assert!(!settled.active);
        assert!(settled.changed);
    }

    #[test]
    fn hovering_separator_in_glide_zoom_preserves_adjacent_magnification() {
        let mut items = items(5);
        items[2] = DockItem::separator(3);
        let metrics = metrics();
        let geometry = DockGeometry::with_items(&items, &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        engine.set_pointer(0.0, Some(cursor), Some(2));
        let mut snapshot = MotionSnapshot::default();
        for frame in 0..45 {
            snapshot = engine.update(
                frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        assert!((snapshot.layout_scales[2] - 1.0).abs() < 1e-4);
        assert!(snapshot.layout_scales[1] > 1.25);
        assert!(snapshot.layout_scales[3] > 1.25);
    }

    #[test]
    fn drag_start_smoothly_exits_magnification_without_snapping() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::with_items(&items, &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        engine.set_pointer(0.0, Some(cursor), Some(2));
        for frame in 0..45 {
            engine.update(
                frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        let _ = engine.set_drag_preview(&items, &geometry, &metrics, Some((2, 3, false)));
        let first = engine.update(
            0.76,
            1.0 / 60.0,
            &items,
            &geometry,
            &metrics,
            &BTreeSet::new(),
        );
        assert!(first.layout_scales[2] > 1.1 && first.layout_scales[2] < 1.65);
        let mut settled = first;
        for frame in 1..60 {
            settled = engine.update(
                0.76 + frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        assert!(settled.layout_scales.iter().all(|&s| s == 1.0));
    }

    #[test]
    fn glide_zoom_uses_stretch_mode_and_other_presets_use_fixed_capsule() {
        let items = items(4);
        let metrics = metrics();
        let geometry = DockGeometry::with_items(&items, &metrics);
        for preset in HoverPreset::ALL {
            let mut engine = engine(preset, LaunchPreset::GlideLaunch);
            let snapshot = engine.update(0.0, 0.0, &items, &geometry, &metrics, &BTreeSet::new());
            let expected = if preset == HoverPreset::GlideZoom {
                LayoutMode::Stretch
            } else {
                LayoutMode::FixedCapsule
            };
            assert_eq!(snapshot.layout_mode, expected, "{preset:?}");
        }
    }

    #[test]
    fn glide_zoom_respects_hover_ms_response_time() {
        let items = items(5);
        let make = |hover_ms| {
            let motion = MotionConfig {
                hover_preset: HoverPreset::GlideZoom,
                hover_ms,
                ..MotionConfig::default()
            };
            let behavior = Behavior::default();
            let metrics = Metrics::new(&Appearance::default(), &behavior, &motion, 1.0);
            let geometry = DockGeometry::with_items(&items, &metrics);
            let mut engine = MotionEngine::new(MotionTuning::new(&behavior, &motion, true));
            let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
            engine.set_pointer(0.0, Some(cursor), Some(2));
            let snap = engine.update(0.025, 0.025, &items, &geometry, &metrics, &BTreeSet::new());
            snap.layout_scales[2]
        };
        let fast = make(80);
        let mid = make(180);
        let slow = make(400);
        assert!(
            fast > mid && mid > slow,
            "fast={fast} mid={mid} slow={slow}"
        );
    }

    #[test]
    fn stationary_settled_pointer_marks_changed_false_and_active_false() {
        let items = items(5);
        let metrics = metrics();
        let geometry = DockGeometry::with_items(&items, &metrics);
        let mut engine = engine(HoverPreset::GlideZoom, LaunchPreset::GlideLaunch);
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        engine.set_pointer(0.0, Some(cursor), Some(2));
        for frame in 0..90 {
            engine.update(
                frame as f64 / 60.0,
                1.0 / 60.0,
                &items,
                &geometry,
                &metrics,
                &BTreeSet::new(),
            );
        }
        let idle = engine.update(
            2.0,
            1.0 / 60.0,
            &items,
            &geometry,
            &metrics,
            &BTreeSet::new(),
        );
        assert!(!idle.active);
        assert!(!idle.changed);
    }
}
