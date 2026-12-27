//! Layout mathematics: DIP→pixel metrics, dock geometry, magnification and
//! hit testing.
//!
//! The dock window is sized once per item-count / DPI change. Inside it the
//! background "breathes": it grows upward and sideways as icons magnify, which
//! keeps the bottom edge of the dock anchored to the screen edge.

use crate::geometry::{Point, Rect, Size};
#[cfg(test)]
use crate::geometry::{clamp01, smoothstep};
use crate::models::{Appearance, Behavior, DockItem, ItemKind, MAX_HOVER_SCALE, MotionConfig};

/// Width of the empty-state hint area, in DIP.
pub const EMPTY_CONTENT_WIDTH_DIP: f32 = 286.0;
/// Largest single frame edge accepted before refusing to allocate.
pub const MAX_FRAME_EDGE: u32 = 16_384;
/// Largest total frame pixel count (64 MiB of RGBA) accepted before refusing.
pub const MAX_FRAME_PIXELS: u64 = 16_777_216;

/// Guards against absurd frame dimensions aborting the process inside the
/// allocator: a pathological item count must degrade to "no frame", not crash.
#[must_use]
pub fn frame_allocatable(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_FRAME_EDGE
        && height <= MAX_FRAME_EDGE
        && u64::from(width) * u64::from(height) <= MAX_FRAME_PIXELS
}

/// Device-pixel metrics derived from the DIP configuration and the current DPI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// Display scaling factor for converting DIPs to device pixels.
    pub scale: f32,
    /// Icon edge length in device pixels.
    pub icon: f32,
    /// Gap between slots in device pixels.
    pub gap: f32,
    /// Dock padding in device pixels.
    pub padding: f32,
    /// Dock corner radius in device pixels.
    pub radius: f32,
    /// Distance to the work-area edge in device pixels.
    pub edge_margin: f32,
    /// Transparent margin reserved for the drop shadow.
    pub shadow: f32,
    /// Extra height above the dock reserved for magnification and tooltips.
    pub headroom: f32,
    /// Extra width on each side reserved for magnified icons.
    pub slack: f32,
    /// Tooltip bubble height.
    pub tooltip_height: f32,
    /// Gap between the icon and its tooltip.
    pub tooltip_gap: f32,
    /// Maximum icon scale (for layout bounds).
    pub max_factor: f32,
    /// Magnification attenuation radius in icon slots.
    pub range_slots: f32,
    /// Width of a separator slot, in device pixels.
    pub separator_width: f32,
    /// Tighter gap around separator slots, in device pixels.
    pub separator_gap: f32,
}

impl Metrics {
    /// Builds the device-pixel metrics from configuration and DPI scale.
    #[must_use]
    pub fn new(
        appearance: &Appearance,
        behavior: &Behavior,
        motion: &MotionConfig,
        dpi_scale: f32,
    ) -> Self {
        let scale = if dpi_scale.is_finite() {
            dpi_scale.clamp(0.5, 4.0)
        } else {
            1.0
        };
        let icon = appearance.icon_size.clamp(24.0, 128.0) * scale;
        let gap = appearance.spacing.clamp(0.0, 48.0) * scale;
        let padding = appearance.padding.clamp(4.0, 48.0) * scale;
        let radius = appearance.corner_radius.clamp(0.0, 64.0) * scale;
        let edge_margin = appearance.edge_margin.max(0.0) * scale;

        let max_factor = if behavior.magnification {
            motion.max_scale.clamp(1.0, MAX_HOVER_SCALE)
        } else {
            1.0
        };
        let range_slots = motion.range_slots.clamp(0.5, 8.0);
        let extra = (max_factor - 1.0) * icon;

        let tooltip_height = 30.0 * scale;
        let tooltip_gap = 9.0 * scale;
        let tooltip_reserve = if behavior.show_tooltips {
            tooltip_height + tooltip_gap
        } else {
            0.0
        };

        let shadow = 24.0 * scale;
        // Reserve room above the dock only for magnification overhang and hover
        // tooltips; the live context menu now renders in its own popup window.
        let headroom = extra + tooltip_reserve + 8.0 * scale;
        // The smoothstep integral across integer slots sums to roughly `range_slots`.
        // Keep half a slot of headroom so peak magnification stretches symmetrically
        // without pushing icons outside the layered window.
        let influence = (range_slots.max(1.0) + 0.5).min(9.0);
        let slack = extra * influence * 0.5 + 8.0 * scale;

        Self {
            scale,
            icon,
            gap,
            padding,
            radius,
            edge_margin,
            shadow,
            headroom,
            slack,
            tooltip_height,
            tooltip_gap,
            max_factor,
            range_slots,
            separator_width: 12.0 * scale,
            separator_gap: 18.0 * scale,
        }
    }

    /// Total layered-window width for `item_count` icons at rest.
    #[must_use]
    pub fn window_width(&self, item_count: usize) -> f32 {
        let content_width = if item_count == 0 {
            EMPTY_CONTENT_WIDTH_DIP * self.scale
        } else {
            item_count as f32 * self.icon + item_count.saturating_sub(1) as f32 * self.gap
        };
        let dock_width = content_width + 2.0 * self.padding;
        (dock_width + 2.0 * (self.shadow + self.slack)).max(440.0 * self.scale)
    }

    /// Maximum window width that stays within both [`MAX_FRAME_EDGE`] and
    /// [`MAX_FRAME_PIXELS`] for the current window height.
    #[must_use]
    pub fn max_allocatable_width(&self) -> f32 {
        let height = self.window_height().ceil().max(1.0) as u64;
        let by_pixels = (MAX_FRAME_PIXELS / height).min(u64::from(MAX_FRAME_EDGE));
        by_pixels.saturating_sub(1).max(1) as f32
    }

    /// Maximum number of items that fit inside `max_width` (and within frame
    /// allocation limits) without shrinking icons below 16 DIP.
    #[must_use]
    pub fn max_visible_items(&self, max_width: f32) -> usize {
        if !max_width.is_finite() || max_width <= 0.0 {
            return 1;
        }
        let min_icon = 16.0 * self.scale;
        let base_icon = self.icon.max(min_icon);
        let ratio = (min_icon / base_icon).min(1.0);
        let gap = (self.gap * ratio).max(0.0);
        let old_extra = (self.max_factor - 1.0) * self.icon;
        let headroom_reserve = (self.headroom - old_extra).max(8.0 * self.scale);
        let extra = (self.max_factor - 1.0) * min_icon;
        let headroom = extra + headroom_reserve;
        let influence = (self.range_slots.max(1.0) + 0.5).min(9.0);
        let slack = extra * influence * 0.5 + 8.0 * self.scale;
        let min_height = (self.shadow + headroom + min_icon + 2.0 * self.padding + self.shadow)
            .ceil()
            .max(1.0) as u64;
        let pixel_cap = (MAX_FRAME_PIXELS / min_height).min(u64::from(MAX_FRAME_EDGE));
        let cap = max_width.min(pixel_cap.saturating_sub(1).max(1) as f32);
        let overhead = 2.0 * (self.shadow + slack + self.padding);
        let usable = (cap - overhead).max(0.0);
        let slot = (min_icon + gap).max(1.0);
        ((usable + gap) / slot).floor().max(1.0) as usize
    }

    /// Shrinks icon/gap/radius/headroom so the window fits `max_width` and stays
    /// within [`MAX_FRAME_EDGE`] / [`MAX_FRAME_PIXELS`]. The persisted
    /// configuration is untouched; this is a display-time fit for tiny screens
    /// or very large configured icon counts.
    pub fn fit_to_width(&mut self, max_width: f32, item_count: usize) {
        if item_count == 0 || !max_width.is_finite() || max_width <= 0.0 {
            return;
        }
        let old_extra = (self.max_factor - 1.0) * self.icon;
        let headroom_reserve = (self.headroom - old_extra).max(8.0 * self.scale);
        let influence = (self.range_slots.max(1.0) + 0.5).min(9.0);
        for _ in 0..8 {
            let cap = max_width.min(self.max_allocatable_width());
            let width = self.window_width(item_count);
            if width <= cap {
                return;
            }
            let ratio = (cap / width).clamp(0.5, 0.99);
            let next_icon = (self.icon * ratio).max(16.0 * self.scale);
            let shrunk = next_icon < self.icon - f32::EPSILON;
            self.icon = next_icon;
            self.gap *= ratio;
            self.radius *= ratio;
            self.separator_width *= ratio;
            self.separator_gap *= ratio;
            let extra = (self.max_factor - 1.0) * self.icon;
            self.headroom = extra + headroom_reserve;
            self.slack = extra * influence * 0.5 + 8.0 * self.scale;
            if !shrunk && self.gap < 0.05 {
                return;
            }
        }
    }

    /// Height of the dock background at rest.
    #[must_use]
    pub fn dock_height(&self) -> f32 {
        self.icon + 2.0 * self.padding
    }

    /// Total height of the layered window (shadow + headroom + dock + shadow).
    #[must_use]
    pub fn window_height(&self) -> f32 {
        self.shadow + self.headroom + self.dock_height() + self.shadow
    }
}

/// Static geometry of a dock with a given item count.
#[derive(Debug, Clone, PartialEq)]
pub struct DockGeometry {
    /// Full layered window size.
    pub window: Size,
    /// Background rectangle at rest.
    pub dock_base: Rect,
    /// Area occupied by the icon slots at rest.
    pub content_base: Rect,
    /// Icon edge length.
    pub icon: f32,
    /// Width of each slot, including separators.
    pub slot_widths: Vec<f32>,
    /// Precomputed horizontal center of each slot at rest.
    slot_centers: Vec<f32>,
    /// Gap after each slot (`len - 1`); separators use tighter gaps.
    pub gaps: Vec<f32>,
    /// Default gap between icons.
    pub gap: f32,
    /// Dock padding.
    pub padding: f32,
    /// Corner radius.
    pub radius: f32,
    /// Shadow margin inside the window.
    pub shadow: f32,
    /// Number of icon slots.
    pub item_count: usize,
}

impl DockGeometry {
    /// Computes the static geometry.
    #[must_use]
    pub fn new(item_count: usize, metrics: &Metrics) -> Self {
        let widths = vec![metrics.icon; item_count];
        let gaps = vec![metrics.gap; item_count.saturating_sub(1)];
        Self::from_widths(widths, gaps, metrics)
    }

    /// Computes geometry with a narrow slot and tighter gaps around separators.
    #[must_use]
    pub fn with_items(items: &[DockItem], metrics: &Metrics) -> Self {
        let kinds: Vec<ItemKind> = items.iter().map(|item| item.kind).collect();
        Self::with_kinds(&kinds, metrics)
    }

    /// Computes geometry from entry kinds alone, avoiding clones of the full
    /// items on per-frame drag-preview paths.
    #[must_use]
    pub fn with_kinds(kinds: &[ItemKind], metrics: &Metrics) -> Self {
        let widths: Vec<f32> = kinds
            .iter()
            .map(|kind| {
                if *kind == ItemKind::Separator {
                    metrics.separator_width
                } else {
                    metrics.icon
                }
            })
            .collect();
        let gaps = kinds
            .windows(2)
            .map(|pair| {
                if pair.contains(&ItemKind::Separator) {
                    metrics.separator_gap
                } else {
                    metrics.gap
                }
            })
            .collect();
        Self::from_widths(widths, gaps, metrics)
    }

    fn from_widths(widths: Vec<f32>, gaps: Vec<f32>, metrics: &Metrics) -> Self {
        let item_count = widths.len();
        let content_width = if item_count == 0 {
            EMPTY_CONTENT_WIDTH_DIP * metrics.scale
        } else {
            widths.iter().sum::<f32>() + gaps.iter().sum::<f32>()
        };
        let dock_width = content_width + 2.0 * metrics.padding;
        let dock_height = metrics.dock_height();
        let window_width = if item_count == 0 {
            metrics.window_width(0)
        } else {
            (dock_width + 2.0 * (metrics.shadow + metrics.slack)).max(440.0 * metrics.scale)
        };
        let window_height = metrics.window_height();

        let dock_base = Rect::new(
            (window_width - dock_width) / 2.0,
            metrics.shadow + metrics.headroom,
            dock_width,
            dock_height,
        );
        let content_base = Rect::new(
            dock_base.x + metrics.padding,
            dock_base.y + metrics.padding,
            content_width,
            metrics.icon,
        );
        let mut slot_centers = Vec::with_capacity(item_count);
        let mut slot_x = content_base.x;
        for (index, width) in widths.iter().enumerate() {
            slot_centers.push(slot_x + width / 2.0);
            slot_x += width + gaps.get(index).copied().unwrap_or(0.0);
        }

        Self {
            window: Size::new(window_width, window_height),
            dock_base,
            content_base,
            icon: metrics.icon,
            slot_widths: widths,
            slot_centers,
            gaps,
            gap: metrics.gap,
            padding: metrics.padding,
            radius: metrics.radius,
            shadow: metrics.shadow,
            item_count,
        }
    }

    /// Returns `true` when the dock has no items (empty-state layout).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.item_count == 0
    }

    /// Returns `true` when slot `index` is a narrow separator.
    #[must_use]
    pub fn is_separator(&self, index: usize) -> bool {
        self.slot_widths
            .get(index)
            .is_some_and(|&width| width < self.icon)
    }

    /// Maximum extra horizontal width the dock capsule may expand while keeping
    /// half a shadow margin clear on both window edges.
    #[must_use]
    pub fn max_stretch_width(&self, metrics: &Metrics) -> f32 {
        (self.window.width - self.dock_base.width - metrics.shadow).max(0.0)
    }

    /// Centered bounding rectangle covering the dock at full horizontal stretch.
    #[must_use]
    pub fn max_stretched_dock(&self, metrics: &Metrics) -> Rect {
        let extra = self.max_stretch_width(metrics);
        Rect::new(
            self.dock_base.x - extra * 0.5,
            self.dock_base.y,
            self.dock_base.width + extra,
            self.dock_base.height,
        )
    }

    /// Precomputed horizontal center of every icon slot at rest.
    #[must_use]
    pub fn slot_centers_slice(&self) -> &[f32] {
        &self.slot_centers
    }

    /// Horizontal center of every icon slot at rest.
    #[must_use]
    pub fn slot_centers(&self) -> Vec<f32> {
        self.slot_centers.clone()
    }

    /// Rectangle of a slot at rest.
    #[cfg(test)]
    #[must_use]
    pub fn slot_rects(&self) -> Vec<Rect> {
        let mut rects = Vec::with_capacity(self.item_count);
        let mut x = self.content_base.x;
        for (index, width) in self.slot_widths.iter().enumerate() {
            rects.push(Rect::new(x, self.content_base.y, *width, self.icon));
            x += width + self.gaps.get(index).copied().unwrap_or(0.0);
        }
        rects
    }
}

// Project the desired centered row into the available interval. The two
// directional passes bound each other without selecting a moving anchor.
// If every icon already fits at its center, both passes leave it there.
fn reflow_group(
    icons: &mut [Rect],
    centers: &[f32],
    base: f32,
    left: f32,
    right: f32,
    bottom: f32,
) {
    if icons.is_empty() {
        return;
    }
    let base_width = base * icons.len() as f32;
    let extra: f32 = icons.iter().map(|icon| icon.width - base).sum();
    let fraction = if extra > 0.0 {
        ((right - left - base_width) / extra).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let mut cursor = left;
    let mut latest = right - base_width - extra * fraction;
    for (icon, center) in icons.iter_mut().zip(centers) {
        let width = base + (icon.width - base) * fraction;
        let desired = center - width / 2.0;
        let x = desired.max(cursor).min(latest);
        *icon = Rect::new(x, bottom - width, width, width);
        cursor = x + width;
        latest += width;
    }
    cursor = right;
    let mut earliest = left + base_width + extra * fraction;
    for (icon, center) in icons.iter_mut().zip(centers).rev() {
        let desired = center - icon.width / 2.0;
        earliest -= icon.width;
        let x = desired.min(cursor - icon.width).max(earliest);
        cursor = x;
        icon.x = (icon.x + x) / 2.0;
    }
}

/// Controls whether magnification stretches the dock capsule horizontally or
/// reflows icons inside the static capsule width.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayoutMode {
    /// Apple-style lateral expansion: gaps, padding and height stay fixed while
    /// the dock stretches symmetrically from its center.
    #[default]
    Stretch,
    /// Legacy static capsule reflow used by secondary hover presets.
    FixedCapsule,
}

/// Snaps a dock capsule rectangle to integer device-pixel bounds shared across
/// native glass, Liquid Glass overlays, Snap rims, and glint strips.
#[must_use]
pub fn snapped_dock_bounds(dock: Rect) -> (i32, i32, u32, u32) {
    (
        dock.x.round() as i32,
        dock.y.round() as i32,
        dock.width.round().max(1.0) as u32,
        dock.height.round().max(1.0) as u32,
    )
}

/// One rendered frame: icon rectangles and dock background.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameLayout {
    /// Animated icon rectangles, indexed like `config.items`.
    pub icons: Vec<Rect>,
    /// Live animated dock background rectangle (`dock_base` at rest).
    pub dock: Rect,
}

impl FrameLayout {
    /// Computes the layout using [`LayoutMode::Stretch`].
    #[must_use]
    pub fn compute(geometry: &DockGeometry, metrics: &Metrics, scales: &[f32]) -> Self {
        Self::compute_with_mode(geometry, metrics, scales, LayoutMode::Stretch)
    }

    /// Computes the layout using an explicit [`LayoutMode`].
    #[must_use]
    pub fn compute_with_mode(
        geometry: &DockGeometry,
        metrics: &Metrics,
        scales: &[f32],
        mode: LayoutMode,
    ) -> Self {
        Self::compute_reusing_with_mode(geometry, metrics, scales, mode, Vec::new())
    }

    /// Computes a fresh layout in a recycled buffer using [`LayoutMode::Stretch`].
    #[must_use]
    pub fn compute_reusing(
        geometry: &DockGeometry,
        metrics: &Metrics,
        scales: &[f32],
        icons: Vec<Rect>,
    ) -> Self {
        Self::compute_reusing_with_mode(geometry, metrics, scales, LayoutMode::Stretch, icons)
    }

    /// Computes a fresh layout in a recycled buffer using an explicit [`LayoutMode`].
    #[must_use]
    pub fn compute_reusing_with_mode(
        geometry: &DockGeometry,
        metrics: &Metrics,
        scales: &[f32],
        mode: LayoutMode,
        mut icons: Vec<Rect>,
    ) -> Self {
        icons.clear();
        let count = scales.len().min(geometry.item_count);
        if count == 0 {
            return Self {
                icons,
                dock: geometry.dock_base,
            };
        }

        let bottom = geometry.dock_base.bottom() - metrics.padding;
        if mode == LayoutMode::Stretch {
            let mut raw_total_extra = 0.0f32;
            for (index, &raw_scale) in scales.iter().enumerate().take(count) {
                let base = geometry.slot_widths[index];
                if base >= geometry.icon {
                    let scale = raw_scale.clamp(1.0, MAX_HOVER_SCALE);
                    raw_total_extra += base * (scale - 1.0);
                }
            }
            if raw_total_extra <= 1e-5 {
                let mut x = geometry.content_base.x;
                for index in 0..count {
                    let width = geometry.slot_widths[index];
                    let height = geometry.icon;
                    icons.push(Rect::new(x, bottom - height, width, height));
                    x += width + geometry.gaps.get(index).copied().unwrap_or(0.0);
                }
                return Self {
                    icons,
                    dock: geometry.dock_base,
                };
            }
            let max_extra = geometry.max_stretch_width(metrics);
            let stretch_fraction = (max_extra / raw_total_extra).clamp(0.0, 1.0);
            let applied_extra = raw_total_extra * stretch_fraction;
            let dock = Rect::new(
                geometry.dock_base.x - applied_extra * 0.5,
                geometry.dock_base.y,
                geometry.dock_base.width + applied_extra,
                geometry.dock_base.height,
            );
            let mut x = geometry.content_base.x - applied_extra * 0.5;
            for (index, &raw_scale) in scales.iter().enumerate().take(count) {
                let base = geometry.slot_widths[index];
                let (width, height) = if base < geometry.icon {
                    (base, geometry.icon)
                } else {
                    let scale = raw_scale.clamp(1.0, MAX_HOVER_SCALE);
                    let size = base + base * (scale - 1.0) * stretch_fraction;
                    (size, size)
                };
                icons.push(Rect::new(x, bottom - height, width, height));
                x += width + geometry.gaps.get(index).copied().unwrap_or(0.0);
            }
            return Self { icons, dock };
        }

        let centers = geometry.slot_centers_slice();
        let mut all_unit = true;
        icons.extend((0..count).map(|index| {
            let base = geometry.slot_widths[index];
            let height = if base < geometry.icon {
                metrics.icon
            } else {
                let scale = scales[index].clamp(1.0, MAX_HOVER_SCALE);
                if scale > 1.0 + f32::EPSILON {
                    all_unit = false;
                }
                base * scale
            };
            let width = if base < geometry.icon { base } else { height };
            Rect::new(centers[index] - width / 2.0, bottom - height, width, height)
        }));

        if !all_unit {
            // Separators are immovable boundaries. The outside groups can use the
            // window's slack, while each inside group uses the gaps at its edges.
            let mut start = 0;
            let mut left = metrics.shadow * 0.5;
            for end in 0..=count {
                if end < count && geometry.slot_widths[end] >= geometry.icon {
                    continue;
                }
                let right = icons
                    .get(end)
                    .map_or(geometry.window.width - metrics.shadow * 0.5, |icon| {
                        icon.left()
                    });
                reflow_group(
                    &mut icons[start..end],
                    &centers[start..end],
                    geometry.icon,
                    left,
                    right,
                    bottom,
                );
                if end < count {
                    left = icons[end].right();
                    start = end + 1;
                }
            }
        }
        Self {
            icons,
            dock: geometry.dock_base,
        }
    }

    /// Index of the icon containing `point`, if any.
    #[must_use]
    pub fn hit_icon(&self, point: Point) -> Option<usize> {
        self.icons.iter().position(|rect| rect.contains(point))
    }

    /// Returns `true` when the point is inside the animated dock background.
    #[must_use]
    pub fn hit_background(&self, point: Point) -> bool {
        self.dock.contains(point)
    }
}

/// Computes the target scale for every icon under the cursor.
#[cfg(test)]
#[must_use]
pub fn target_scales(
    count: usize,
    cursor: Option<Point>,
    geometry: &DockGeometry,
    metrics: &Metrics,
    behavior: &Behavior,
) -> Vec<f32> {
    let mut scales = vec![1.0; count];
    if count == 0 || !behavior.magnification || metrics.max_factor <= 1.0 {
        return scales;
    }
    let Some(cursor) = cursor else {
        return scales;
    };
    if !cursor.y.is_finite() || !cursor.x.is_finite() {
        return scales;
    }
    // Hovering far outside the dock (e.g. on the tooltip/transparent margin)
    // should not magnify anything.
    if cursor.y < geometry.dock_base.top() - metrics.headroom || cursor.y > geometry.window.height {
        return scales;
    }

    let range = (metrics.range_slots.max(0.5)) * (metrics.icon + metrics.gap);
    let factor = metrics.max_factor;
    for (index, center) in geometry
        .slot_centers_slice()
        .iter()
        .copied()
        .enumerate()
        .take(count)
    {
        let distance = (center - cursor.x).abs();
        let t = clamp01(1.0 - distance / range);
        let weight = smoothstep(t);
        scales[index] = 1.0 + (factor - 1.0) * weight;
    }
    scales
}

/// Computes the tooltip bubble rectangle for a hovered icon.
#[must_use]
pub fn tooltip_rect(
    icon: Rect,
    text_width: f32,
    geometry: &DockGeometry,
    metrics: &Metrics,
) -> Rect {
    let width = (text_width + 22.0 * metrics.scale).max(52.0 * metrics.scale);
    let height = metrics.tooltip_height;
    let ideal_x = icon.center().x - width / 2.0;
    let min_x = geometry.shadow * 0.25;
    let max_x = geometry.window.width - geometry.shadow * 0.25;
    let x = ideal_x.clamp(min_x, (max_x - width).max(min_x));
    let y = (icon.top() - metrics.tooltip_gap - height).max(geometry.shadow * 0.25);
    Rect::new(x, y, width, height)
}

/// Computes the insertion index for a horizontal drag at `x`.
///
/// The returned value is in `0..=icons.len()` and refers to the icon list
/// passed in (which may already have the dragged item removed).
#[must_use]
pub fn insertion_index(icons: &[Rect], x: f32) -> usize {
    for (index, rect) in icons.iter().enumerate() {
        if x < rect.center().x {
            return index;
        }
    }
    icons.len()
}

/// Computes the insertion index for a horizontal drag at `x`, skipping `excluded`.
///
/// The returned index is in `0..=remaining_len` where `remaining_len` is
/// `icons.len()` minus 1 if `excluded < icons.len()`.
#[must_use]
pub fn insertion_index_excluding(icons: &[Rect], excluded: usize, x: f32) -> usize {
    let mut logical = 0usize;
    for (index, rect) in icons.iter().enumerate() {
        if index == excluded {
            continue;
        }
        if x < rect.center().x {
            return logical;
        }
        logical += 1;
    }
    logical
}

/// Computes preview slot centers and the opened landing center X during an
/// active drag-reorder session.
///
/// The resulting vector is aligned with `items` and matches `geometry`'s
/// horizontal center so the dock capsule stays anchored even when separators
/// change edge spacing.
#[must_use]
pub fn drag_preview_slot_centers(
    items: &[DockItem],
    geometry: &DockGeometry,
    metrics: &Metrics,
    from: usize,
    insertion: usize,
    removing: bool,
) -> (Vec<f32>, Option<f32>) {
    let base = geometry.slot_centers_slice();
    if items.is_empty() || from >= items.len() {
        return (base.to_vec(), None);
    }

    let mut targets = base.to_vec();
    if removing {
        let mut remaining = Vec::with_capacity(items.len() - 1);
        let mut orig_indices = Vec::with_capacity(items.len() - 1);
        for (index, item) in items.iter().enumerate() {
            if index != from {
                remaining.push(item.kind);
                orig_indices.push(index);
            }
        }
        if remaining.is_empty() {
            return (targets, None);
        }
        let preview = DockGeometry::with_kinds(&remaining, metrics);
        let shift = geometry.dock_base.center().x - preview.dock_base.center().x;
        for (preview_idx, orig_idx) in orig_indices.into_iter().enumerate() {
            if let Some(&center) = preview.slot_centers_slice().get(preview_idx) {
                targets[orig_idx] = center + shift;
            }
        }
        return (targets, None);
    }

    let remaining_len = items.len() - 1;
    let to = insertion.min(remaining_len);
    let mut reordered = Vec::with_capacity(items.len());
    let mut orig_for_preview: Vec<usize> = Vec::with_capacity(items.len());
    let mut logical = 0usize;
    let mut inserted = false;
    for (index, item) in items.iter().enumerate() {
        if index == from {
            continue;
        }
        if logical == to && !inserted {
            reordered.push(items[from].kind);
            orig_for_preview.push(from);
            inserted = true;
        }
        reordered.push(item.kind);
        orig_for_preview.push(index);
        logical += 1;
    }
    if !inserted {
        reordered.push(items[from].kind);
        orig_for_preview.push(from);
    }

    let preview = DockGeometry::with_kinds(&reordered, metrics);
    let shift = geometry.dock_base.center().x - preview.dock_base.center().x;
    for (preview_idx, orig_idx) in orig_for_preview.into_iter().enumerate() {
        if let Some(&center) = preview.slot_centers_slice().get(preview_idx) {
            targets[orig_idx] = center + shift;
        }
    }
    let insertion_center = preview
        .slot_centers_slice()
        .get(to)
        .map(|center| center + shift);
    (targets, insertion_center)
}

/// Horizontal position of the insertion indicator, skipping `excluded`.
#[cfg(test)]
#[must_use]
pub fn insertion_x_excluding(
    icons: &[Rect],
    excluded: usize,
    index: usize,
    gap: f32,
) -> Option<f32> {
    let remaining = icons
        .len()
        .saturating_sub(usize::from(excluded < icons.len()));
    if remaining == 0 {
        return None;
    }
    let index = index.min(remaining);
    let nth = |target: usize| -> Option<Rect> {
        icons
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != excluded)
            .nth(target)
            .map(|(_, rect)| *rect)
    };
    if index == 0 {
        nth(0).map(|first| first.left() - gap / 2.0)
    } else if index == remaining {
        nth(remaining - 1).map(|last| last.right() + gap / 2.0)
    } else {
        nth(index - 1)
            .zip(nth(index))
            .map(|(prev, next)| (prev.right() + next.left()) / 2.0)
    }
}

/// Horizontal position of the insertion indicator.
#[cfg(test)]
#[must_use]
pub fn insertion_x(icons: &[Rect], index: usize, gap: f32) -> Option<f32> {
    if icons.is_empty() {
        return None;
    }
    let index = index.min(icons.len());
    if index == 0 {
        Some(icons[0].left() - gap / 2.0)
    } else if index == icons.len() {
        Some(icons[icons.len() - 1].right() + gap / 2.0)
    } else {
        Some((icons[index - 1].right() + icons[index].left()) / 2.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Appearance, Behavior, MotionConfig};

    fn metrics() -> Metrics {
        Metrics::new(
            &Appearance::default(),
            &Behavior::default(),
            &MotionConfig::default(),
            1.0,
        )
    }

    #[test]
    fn geometry_for_zero_items_has_hint_width() {
        let geometry = DockGeometry::new(0, &metrics());
        assert!(geometry.is_empty());
        assert!((geometry.content_base.width - EMPTY_CONTENT_WIDTH_DIP).abs() < 0.01);
        assert_eq!(geometry.slot_centers().len(), 0);
    }

    #[test]
    fn geometry_grows_with_items() {
        let m = metrics();
        let one = DockGeometry::new(1, &m);
        let two = DockGeometry::new(2, &m);
        assert!((two.content_base.width - (one.content_base.width + 48.0 + 18.0)).abs() < 0.01);
        assert!(!one.is_empty());
    }

    #[test]
    fn slot_centers_are_uniform() {
        let geometry = DockGeometry::new(5, &metrics());
        let centers = geometry.slot_centers_slice();
        assert_eq!(centers.len(), 5);
        for pair in centers.windows(2) {
            assert!((pair[1] - pair[0] - 66.0).abs() < 0.01);
        }
    }

    #[test]
    fn unit_scales_reproduce_slots() {
        let m = metrics();
        let geometry = DockGeometry::new(7, &m);
        let scales = vec![1.0; 7];
        let frame = FrameLayout::compute(&geometry, &m, &scales);
        let slots = geometry.slot_rects();
        for (icon, slot) in frame.icons.iter().zip(slots.iter()) {
            assert!((icon.left() - slot.left()).abs() < 0.01);
            assert!((icon.bottom() - slot.bottom()).abs() < 0.01);
            assert!((icon.width - slot.width).abs() < 0.01);
        }
    }

    #[test]
    fn layout_never_shrinks_application_slots() {
        let m = metrics();
        let geometry = DockGeometry::new(2, &m);
        let frame = FrameLayout::compute(&geometry, &m, &[0.2, 1.0]);
        assert!((frame.icons[0].width - m.icon).abs() < 0.01);
        assert!((frame.icons[0].height - m.icon).abs() < 0.01);
    }

    #[test]
    fn separator_slot_is_narrow_and_stays_fixed() {
        let m = metrics();
        let items = [
            DockItem::application(1, "One", "C:\\one.exe"),
            DockItem::separator(2),
            DockItem::application(3, "Three", "C:\\three.exe"),
        ];
        let geometry = DockGeometry::with_items(&items, &m);
        assert!((geometry.slot_widths[1] - m.separator_width).abs() < 0.01);
        assert!((geometry.gaps[0] - m.separator_gap).abs() < 0.01);
        assert!((geometry.gaps[1] - m.separator_gap).abs() < 0.01);
        let icon_edge_gap = geometry.gaps[0] + geometry.slot_widths[1] + geometry.gaps[1];
        assert!(
            (icon_edge_gap - (m.gap * 2.0 + m.separator_width)).abs() < 0.01,
            "separator keeps the original wide slot"
        );
        let scales = [1.35, 1.0, 1.35];
        let frame = FrameLayout::compute(&geometry, &m, &scales);
        assert!((frame.icons[1].width - m.separator_width).abs() < 0.01);
        assert!((frame.icons[1].height - m.icon).abs() < 0.01);
        assert!((frame.icons[1].center().x - geometry.slot_centers()[1]).abs() < 0.01);
        assert!(frame.icons[0].width > frame.icons[1].width);
    }

    #[test]
    fn separator_stays_at_its_base_center_during_reflow() {
        let appearance = Appearance::default();
        let behavior = Behavior::default();
        let motion = MotionConfig {
            max_scale: 2.6,
            ..MotionConfig::default()
        };
        let m = Metrics::new(&appearance, &behavior, &motion, 1.0);
        let items = [
            DockItem::application(1, "One", "C:\\one.exe"),
            DockItem::separator(2),
            DockItem::application(3, "Three", "C:\\three.exe"),
        ];
        let geometry = DockGeometry::with_items(&items, &m);
        let frame = FrameLayout::compute(&geometry, &m, &[2.6, 1.0, 2.6]);
        assert!((frame.icons[1].center().x - geometry.slot_centers()[1]).abs() < 0.01);
        assert!((frame.icons[1].width - m.separator_width).abs() < 0.01);
    }

    #[test]
    fn two_x_reflow_is_continuous_across_a_slot_midpoint() {
        let config = MotionConfig {
            max_scale: 2.0,
            ..MotionConfig::default()
        };
        let behavior = Behavior::default();
        let m = Metrics::new(&Appearance::default(), &behavior, &config, 1.0);
        let geometry = DockGeometry::new(10, &m);
        let centers = geometry.slot_centers_slice();
        let x = (centers[4] + centers[5]) / 2.0;
        let frame_at = |x| {
            let cursor = Point::new(x, geometry.content_base.center().y);
            let scales = target_scales(10, Some(cursor), &geometry, &m, &behavior);
            FrameLayout::compute(&geometry, &m, &scales)
        };
        for (a, b) in frame_at(x - 0.01)
            .icons
            .iter()
            .zip(frame_at(x + 0.01).icons)
        {
            assert!((a.center().x - b.center().x).abs() < 0.1);
        }
    }

    #[test]
    fn group_spends_gaps_before_shrinking_all_increments_proportionally() {
        let m = metrics();
        let items = [
            DockItem::separator(1),
            DockItem::application(2, "A", "a.exe"),
            DockItem::application(3, "B", "b.exe"),
            DockItem::separator(4),
        ];
        let g = DockGeometry::with_items(&items, &m);
        let gap_used =
            FrameLayout::compute_with_mode(&g, &m, &[1.0, 1.5, 1.5, 1.0], LayoutMode::FixedCapsule);
        assert!((gap_used.icons[1].width - m.icon * 1.5).abs() < 0.01);
        let squeezed =
            FrameLayout::compute_with_mode(&g, &m, &[2.0, 2.0, 1.5, 2.0], LayoutMode::FixedCapsule);
        let icons = squeezed.icons;
        assert!(icons[1].width < m.icon * 2.0);
        assert!(((icons[1].width - m.icon) / (icons[2].width - m.icon) - 2.0).abs() < 0.01);
        assert!(
            icons
                .windows(2)
                .all(|pair| pair[0].right() <= pair[1].left() + 0.01)
        );
        assert_eq!(icons[0], g.slot_rects()[0]);
        assert_eq!(icons[3], g.slot_rects()[3]);
    }

    #[test]
    fn magnification_is_bounded_and_peaks_at_cursor() {
        let m = metrics();
        let geometry = DockGeometry::new(6, &m);
        let behavior = Behavior::default();
        let cursor = Point::new(geometry.slot_centers()[3], geometry.content_base.center().y);
        let scales = target_scales(6, Some(cursor), &geometry, &m, &behavior);
        assert!((scales[3] - 1.65).abs() < 0.001);
        assert!((scales[0] - 1.0).abs() < 0.001);
        assert!(scales.iter().all(|scale| *scale >= 1.0 && *scale <= 1.65));
    }

    #[test]
    fn magnified_icons_stay_inside_window_at_extremes() {
        let m = metrics();
        let geometry = DockGeometry::new(10, &m);
        let behavior = Behavior::default();
        for index in [0usize, 9] {
            let cursor = Point::new(
                geometry.slot_centers()[index],
                geometry.content_base.center().y,
            );
            let scales = target_scales(10, Some(cursor), &geometry, &m, &behavior);
            let frame = FrameLayout::compute(&geometry, &m, &scales);
            for icon in &frame.icons {
                assert!(icon.left() >= 0.0, "left {}", icon.left());
                assert!(
                    icon.right() <= geometry.window.width,
                    "right {}",
                    icon.right()
                );
            }
            assert!(frame.dock.left() >= 0.0);
            assert!(frame.dock.right() <= geometry.window.width);
        }
    }

    #[test]
    fn default_magnification_keeps_fixed_centres_and_bottom() {
        let m = metrics();
        let geometry = DockGeometry::new(5, &m);
        let behavior = Behavior::default();
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        let scales = target_scales(5, Some(cursor), &geometry, &m, &behavior);
        let base_bottom = geometry.slot_rects()[0].bottom();

        let small_motion = MotionConfig {
            max_scale: 1.35,
            range_slots: 1.7,
            ..MotionConfig::default()
        };
        let small_m = Metrics::new(&Appearance::default(), &behavior, &small_motion, 1.0);
        let small_geometry = DockGeometry::new(5, &small_m);
        let small_cursor = Point::new(
            small_geometry.slot_centers()[2],
            small_geometry.content_base.center().y,
        );
        let small_scales =
            target_scales(5, Some(small_cursor), &small_geometry, &small_m, &behavior);
        let small_bottom = small_geometry.slot_rects()[0].bottom();
        let fixed = FrameLayout::compute_with_mode(
            &small_geometry,
            &small_m,
            &small_scales,
            LayoutMode::FixedCapsule,
        );
        assert_eq!(fixed.dock, small_geometry.dock_base);
        for (index, icon) in fixed.icons.iter().enumerate() {
            assert!((icon.center().x - small_geometry.slot_centers()[index]).abs() < 0.01);
            assert!((icon.bottom() - small_bottom).abs() < 0.01);
        }

        let stretch = FrameLayout::compute_with_mode(&geometry, &m, &scales, LayoutMode::Stretch);
        assert!(stretch.dock.width > geometry.dock_base.width);
        assert!((stretch.dock.height - geometry.dock_base.height).abs() < 0.01);
        assert!((stretch.dock.bottom() - geometry.dock_base.bottom()).abs() < 0.01);
        assert!((stretch.dock.center().x - geometry.dock_base.center().x).abs() < 0.01);
        assert!((stretch.icons[0].left() - stretch.dock.left() - m.padding).abs() < 0.01);
        assert!((stretch.dock.right() - stretch.icons[4].right() - m.padding).abs() < 0.01);
        for pair in stretch.icons.windows(2) {
            assert!((pair[1].left() - pair[0].right() - m.gap).abs() < 0.01);
        }
        for icon in &stretch.icons {
            assert!((icon.bottom() - base_bottom).abs() < 0.01);
        }
        assert!(stretch.icons[2].width > m.icon);
    }

    #[test]
    fn stretch_seven_icon_theoretical_values() {
        let appearance = Appearance {
            icon_size: 48.0,
            spacing: 18.0,
            padding: 14.0,
            ..Appearance::default()
        };
        let behavior = Behavior::default();
        let motion = MotionConfig {
            max_scale: 1.65,
            range_slots: 2.5,
            ..MotionConfig::default()
        };
        let m = Metrics::new(&appearance, &behavior, &motion, 1.0);
        let geometry = DockGeometry::new(7, &m);
        assert!((geometry.dock_base.width - 472.0).abs() < 0.01);
        assert!((geometry.dock_base.height - 76.0).abs() < 0.01);

        let cursor = Point::new(geometry.slot_centers()[3], geometry.content_base.center().y);
        let scales = target_scales(7, Some(cursor), &geometry, &m, &behavior);
        let frame = FrameLayout::compute(&geometry, &m, &scales);
        assert!((frame.icons[3].width - 79.2).abs() < 0.05);
        assert!((frame.icons[2].width - 68.22).abs() < 0.05);
        assert!((frame.icons[4].width - 68.22).abs() < 0.05);
        assert!((frame.icons[1].width - 51.24).abs() < 0.05);
        assert!((frame.icons[5].width - 51.24).abs() < 0.05);
        assert!((frame.icons[0].width - 48.0).abs() < 0.01);
        assert!((frame.icons[6].width - 48.0).abs() < 0.01);
        assert!((frame.dock.width - 550.12).abs() < 0.1);
        let side_ext = (frame.dock.width - geometry.dock_base.width) * 0.5;
        assert!((side_ext - 39.06).abs() < 0.1);
        assert!((frame.dock.height - 76.0).abs() < 0.01);
        assert!((frame.dock.bottom() - geometry.dock_base.bottom()).abs() < 0.01);
        assert!((frame.dock.center().x - geometry.dock_base.center().x).abs() < 0.01);
        assert!((frame.icons[0].left() - frame.dock.left() - 14.0).abs() < 0.01);
        assert!((frame.dock.right() - frame.icons[6].right() - 14.0).abs() < 0.01);
        for pair in frame.icons.windows(2) {
            assert!((pair[1].left() - pair[0].right() - 18.0).abs() < 0.01);
        }
    }

    #[test]
    fn separator_moves_with_stretch_and_keeps_own_size() {
        let m = metrics();
        let items = [
            DockItem::application(1, "One", "C:\\one.exe"),
            DockItem::application(2, "Two", "C:\\two.exe"),
            DockItem::separator(3),
            DockItem::application(4, "Four", "C:\\four.exe"),
        ];
        let geometry = DockGeometry::with_items(&items, &m);
        let scales = [1.65, 1.4, 1.0, 1.0];
        let frame = FrameLayout::compute(&geometry, &m, &scales);
        assert!((frame.icons[2].width - m.separator_width).abs() < 0.01);
        assert!((frame.icons[2].height - m.icon).abs() < 0.01);
        assert!(frame.icons[2].center().x > geometry.slot_centers()[2] + 5.0);
        assert!((frame.icons[2].left() - frame.icons[1].right() - geometry.gaps[1]).abs() < 0.01);
        assert!((frame.icons[3].left() - frame.icons[2].right() - geometry.gaps[2]).abs() < 0.01);
    }

    #[test]
    fn stretch_clamps_proportionally_when_window_space_is_tight() {
        let appearance = Appearance::default();
        let behavior = Behavior::default();
        let motion = MotionConfig {
            max_scale: 3.5,
            range_slots: 8.0,
            ..MotionConfig::default()
        };
        let mut m = Metrics::new(&appearance, &behavior, &motion, 1.0);
        m.fit_to_width(900.0, 12);
        let geometry = DockGeometry::new(12, &m);
        let frame = FrameLayout::compute(&geometry, &m, &[3.5; 12]);
        assert!(frame.dock.left() >= m.shadow * 0.5 - 0.05);
        assert!(frame.dock.right() <= geometry.window.width - m.shadow * 0.5 + 0.05);
        assert!(
            frame
                .icons
                .windows(2)
                .all(|pair| pair[0].right() <= pair[1].left() + 0.01)
        );
        // Every icon shares the same proportional clamp factor.
        let first_ratio = (frame.icons[0].width - m.icon) / (2.5 * m.icon);
        for icon in &frame.icons {
            let ratio = (icon.width - m.icon) / (2.5 * m.icon);
            assert!((ratio - first_ratio).abs() < 0.01);
        }
    }

    #[test]
    fn stretch_returns_exactly_to_rest_geometry() {
        let m = metrics();
        let items = [
            DockItem::application(1, "One", "C:\\one.exe"),
            DockItem::separator(2),
            DockItem::application(3, "Three", "C:\\three.exe"),
        ];
        let geometry = DockGeometry::with_items(&items, &m);
        let frame = FrameLayout::compute(&geometry, &m, &[1.0; 3]);
        assert_eq!(frame.dock, geometry.dock_base);
        assert_eq!(frame.icons, geometry.slot_rects());
    }

    #[test]
    fn max_hover_scale_three_point_five_is_not_clamped() {
        let appearance = Appearance::default();
        let behavior = Behavior::default();
        let motion = MotionConfig {
            max_scale: 3.5,
            ..MotionConfig::default()
        };
        let m = Metrics::new(&appearance, &behavior, &motion, 1.0);
        assert!((m.max_factor - 3.5).abs() < 0.001);
        let geometry = DockGeometry::new(5, &m);
        let cursor = Point::new(geometry.slot_centers()[2], geometry.content_base.center().y);
        let scales = target_scales(5, Some(cursor), &geometry, &m, &behavior);
        assert!((scales[2] - 3.5).abs() < 0.01);
        let frame = FrameLayout::compute(&geometry, &m, &scales);
        assert!(frame.icons[2].width > 3.0 * 48.0);
    }

    #[test]
    fn disabled_magnification_returns_unit_scales() {
        let m = metrics();
        let geometry = DockGeometry::new(4, &m);
        let behavior = Behavior {
            magnification: false,
            ..Behavior::default()
        };
        let cursor = Point::new(10.0, 10.0);
        let scales = target_scales(4, Some(cursor), &geometry, &m, &behavior);
        assert!(
            scales
                .iter()
                .all(|scale| (*scale - 1.0).abs() < f32::EPSILON)
        );
    }

    #[test]
    fn hit_test_is_half_open() {
        let m = metrics();
        let geometry = DockGeometry::new(3, &m);
        let frame = FrameLayout::compute(&geometry, &m, &[1.0; 3]);
        let rect = frame.icons[1];
        assert_eq!(frame.hit_icon(rect.center()), Some(1));
        assert_eq!(
            frame.hit_icon(Point::new(rect.right(), rect.center().y)),
            None
        );
        assert_eq!(frame.hit_icon(Point::new(rect.x, rect.center().y)), Some(1));
    }

    #[test]
    fn insertion_index_matches_centers() {
        let m = metrics();
        let geometry = DockGeometry::new(4, &m);
        let frame = FrameLayout::compute(&geometry, &m, &[1.0; 4]);
        let icons = &frame.icons;
        assert_eq!(insertion_index(icons, -100.0), 0);
        assert_eq!(insertion_index(icons, 100_000.0), 4);
        assert_eq!(insertion_index(icons, icons[2].center().x - 1.0), 2);
        assert_eq!(insertion_index(icons, icons[2].center().x + 1.0), 3);
    }

    #[test]
    fn oversized_icon_sets_fit_the_work_area() {
        let appearance = Appearance {
            icon_size: 128.0,
            ..Appearance::default()
        };
        let behavior = Behavior::default();
        let motion = MotionConfig {
            max_scale: 2.0,
            range_slots: 8.0,
            ..MotionConfig::default()
        };
        let mut m = Metrics::new(&appearance, &behavior, &motion, 1.0);
        let count = 20;
        assert!(m.window_width(count) > 1920.0);
        m.fit_to_width(1920.0, count);
        assert!(
            m.window_width(count) <= 1920.5,
            "width {}",
            m.window_width(count)
        );
        let geometry = DockGeometry::new(count, &m);
        assert!((geometry.window.width - m.window_width(count)).abs() < 0.01);
    }

    #[test]
    fn insertion_excluding_matches_filtered_list() {
        let m = metrics();
        let geometry = DockGeometry::new(5, &m);
        let frame = FrameLayout::compute(&geometry, &m, &[1.0; 5]);
        let icons = &frame.icons;
        for excluded in 0..icons.len() {
            let remaining: Vec<Rect> = icons
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != excluded)
                .map(|(_, r)| *r)
                .collect();
            for probe_x in [
                -50.0,
                icons[0].left(),
                icons[1].center().x,
                icons[2].center().x + 5.0,
                icons[4].right() + 50.0,
            ] {
                let idx_ex = insertion_index_excluding(icons, excluded, probe_x);
                let idx_ref = insertion_index(&remaining, probe_x);
                assert_eq!(idx_ex, idx_ref);
                assert_eq!(
                    insertion_x_excluding(icons, excluded, idx_ex, geometry.gap),
                    insertion_x(&remaining, idx_ref, geometry.gap),
                );
            }
        }
        assert_eq!(insertion_index_excluding(&icons[..1], 0, 10.0), 0);
        assert_eq!(insertion_x_excluding(&icons[..1], 0, 0, geometry.gap), None);
    }

    #[test]
    fn tooltip_stays_inside_window() {
        let m = metrics();
        let geometry = DockGeometry::new(12, &m);
        let frame = FrameLayout::compute(&geometry, &m, &[1.0; 12]);
        for icon in &frame.icons {
            let tip = tooltip_rect(*icon, 120.0, &geometry, &m);
            assert!(tip.left() >= 0.0);
            assert!(tip.right() <= geometry.window.width);
            assert!(tip.top() >= 0.0);
        }
    }

    #[test]
    fn drag_preview_shifts_neighbours_and_handles_removal() {
        let m = metrics();
        let items = vec![
            DockItem::application(1, "One", "C:\\one.exe"),
            DockItem::separator(2),
            DockItem::application(3, "Two", "C:\\two.exe"),
            DockItem::application(4, "Three", "C:\\three.exe"),
        ];
        let geometry = DockGeometry::with_items(&items, &m);
        let (targets, gap_x) = drag_preview_slot_centers(&items, &geometry, &m, 0, 2, false);
        assert!(targets[1] < geometry.slot_centers_slice()[1]);
        assert!(targets[2] < geometry.slot_centers_slice()[2]);
        assert!((targets[3] - geometry.slot_centers_slice()[3]).abs() < 0.01);
        assert!(gap_x.is_some());

        let (remove_targets, remove_gap) =
            drag_preview_slot_centers(&items, &geometry, &m, 0, 2, true);
        assert!(remove_gap.is_none());
        assert!(remove_targets[1] < geometry.slot_centers_slice()[1]);
        assert!(remove_targets[3] < geometry.slot_centers_slice()[3]);
    }

    #[test]
    fn fit_to_width_recomputes_headroom_and_limits_500_items() {
        for dpi in [1.0f32, 1.25, 2.0, 4.0] {
            let mut m = Metrics::new(
                &Appearance::default(),
                &Behavior::default(),
                &MotionConfig::default(),
                dpi,
            );
            let orig_headroom = m.headroom;
            let work_width = 1920.0 * dpi;
            let visible = m.max_visible_items(work_width);
            assert!((1..=500).contains(&visible), "dpi={dpi} visible={visible}");
            m.fit_to_width(work_width, visible);
            assert!(
                m.headroom <= orig_headroom + 0.01,
                "dpi={dpi} headroom did not shrink: {orig_headroom} -> {}",
                m.headroom
            );
            let w = m.window_width(visible).ceil().max(1.0) as u32;
            let h = m.window_height().ceil().max(1.0) as u32;
            assert!(
                frame_allocatable(w, h),
                "dpi={dpi} visible={visible} frame={w}x{h} exceeds limits"
            );
        }

        // Shrinking a wide dock must also shrink headroom proportionally.
        let mut narrow = Metrics::new(
            &Appearance::default(),
            &Behavior::default(),
            &MotionConfig::default(),
            1.25,
        );
        let before = narrow.headroom;
        narrow.fit_to_width(700.0, 20);
        assert!(narrow.headroom < before);
    }
}
