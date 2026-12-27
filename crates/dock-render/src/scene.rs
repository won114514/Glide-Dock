//! Dock scene preparation: converts domain state and motion into a `DockFrame`.

use std::borrow::Cow;
use std::sync::Arc;

use dock_core::layout::tooltip_rect;
use dock_core::models::{BackgroundStyle, DockConfig};
use dock_core::theme::{Color as ThemeColor, Palette};
use dock_core::{DockGeometry, DockItem, DockState, FrameLayout, IconMotion, Metrics, Point, Rect};
use tiny_skia::{Pixmap, Transform};

use crate::cache::{
    LiquidCapsKey, LiquidOverlayKey, LiquidRefractedKey, PlaceholderKey, RenderCaches,
};
use crate::frame::DockFrame;
use crate::icons::{self, IconSource};
use crate::liquid_glass;
use crate::painter;
use crate::text_backend::{TextBackend, Weight};

/// A drag in progress, prepared for rendering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragVisual {
    /// Index of the dragged item.
    pub index: usize,
    /// Pointer position in window-local pixels.
    pub cursor: Point,
    /// Offset of the grab point from the icon's left edge.
    pub grab_dx: f32,
    /// Horizontal position of the insertion indicator, if any.
    pub insertion_x: Option<f32>,
    /// `true` once the drag threshold has been crossed.
    pub active: bool,
    /// `true` when dragged above the dock into the removal zone.
    pub removing: bool,
}

/// Pre-cropped background wallpaper pixels paired with the capsule's live
/// rectangle and the full stretched band inside `pixels`, used for SDF refraction.
#[derive(Debug, Clone)]
pub struct LiquidBackdropSource {
    /// Opaque premultiplied RGBA wallpaper patch covering the full stretch band
    /// plus refraction/blur padding.
    pub pixels: Arc<Pixmap>,
    /// Live animated capsule rectangle in `pixels` local coordinates.
    pub dock_rect: Rect,
    /// Full pre-blurred stretch band rectangle in `pixels` local coordinates.
    pub band_rect: Rect,
    /// Monotonic generation tag invalidating the cached refracted band.
    pub generation: u64,
}

/// Everything the renderer needs for one dock frame.
pub struct DockScene<'a> {
    /// Persisted configuration (appearance, items, opacity).
    pub config: &'a DockConfig,
    /// Device pixel metrics.
    pub metrics: &'a Metrics,
    /// Static dock geometry.
    pub geometry: &'a DockGeometry,
    /// Animated frame layout.
    pub layout: &'a FrameLayout,
    /// Per-item interaction transforms, aligned with `config.items`.
    pub animations: &'a [IconMotion],
    /// Runtime state.
    pub state: &'a DockState,
    /// Resolved palette.
    pub palette: Palette,
    /// Icon provider.
    pub icons: &'a dyn IconSource,

    /// Tooltip fade progress in `0..=1`.
    pub tooltip_progress: f32,
    /// First index in `config.items` represented by `layout.icons[0]` and `animations[0]`.
    pub item_offset: usize,
    /// Transient error message.
    pub error: Option<&'a str>,
    /// Error bubble fade progress in `0..=1`.
    pub error_progress: f32,
    /// Drag visual state.
    pub drag: Option<DragVisual>,
    /// When true, a Windows.UI.Composition host-backdrop window paints the
    /// live glass behind the dock.
    pub native_glass: bool,
    /// Optional interactive Liquid Glass glint `(window_local_x, strength)`.
    pub liquid_glint: Option<(f32, f32)>,
    /// Optional pre-cropped static wallpaper patch for true SDF Snell refraction.
    pub liquid_backdrop: Option<&'a LiquidBackdropSource>,
}

/// Start-menu artwork style selected from the host Windows version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartMenuStyle {
    /// Windows 10 taskbar: four slanted panes.
    Windows10,
    /// Windows 11 taskbar: four flat blue squares.
    #[default]
    Windows11,
}

pub(crate) fn prepare_dock_frame(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    start_style: StartMenuStyle,
    scene: &DockScene<'_>,
    scratch: Option<DockFrame>,
) -> DockFrame {
    let width = scene.geometry.window.width.ceil().max(1.0) as u32;
    let height = scene.geometry.window.height.ceil().max(1.0) as u32;
    let mut frame = scratch.unwrap_or_else(|| DockFrame::new(width, height));
    frame.width = width;
    frame.height = height;
    frame.interactive_dock_backdrop = None;
    frame.clip_bottom = None;
    frame.resting_icon_px = Some(scene.metrics.icon.round().max(1.0) as u32);
    let dock = scene.layout.dock;
    let radius = scene.geometry.radius;
    let margin = 6.0 * scene.metrics.scale;
    frame.hit_shape(dock.inset(-margin), radius + margin);
    let configured_style = scene.config.appearance.background_style;
    let opacity = scene.config.appearance.opacity.clamp(0.0, 1.0);
    let (dock_x_i, dock_y_i, dock_w, dock_h) = dock_core::snapped_dock_bounds(dock);
    let dock_x = dock_x_i as f32;
    let dock_y = dock_y_i as f32;
    let scale = scene.metrics.scale;
    let theme = scene.palette.theme;
    let opacity_u8 = (opacity * 255.0).round().clamp(0.0, 255.0) as u8;
    let mut drew_liquid_refraction = false;
    let key = LiquidOverlayKey {
        height: dock_h,
        radius_bits: radius.to_bits(),
        scale_bits: scale.to_bits(),
        dark: theme == dock_core::theme::ResolvedTheme::Dark,
        opacity_u8,
    };
    let mut overlay = None;
    if configured_style == BackgroundStyle::LiquidGlass {
        let source = scene.liquid_backdrop;
        let refracted_key = source.map(|b| LiquidRefractedKey {
            generation: b.generation,
            band_x_bits: b.band_rect.x.to_bits(),
            band_y_bits: b.band_rect.y.to_bits(),
            band_w: b.band_rect.width.round().max(1.0) as u32,
            band_h: b.band_rect.height.round().max(1.0) as u32,
            radius_bits: key.radius_bits,
            scale_bits: key.scale_bits,
            dark: key.dark,
            opacity_u8,
        });
        let asynchronous = caches.worker.notify.is_some();
        let (ready_overlay, ready_refracted) = if asynchronous {
            caches.worker.prepare(
                (key, refracted_key),
                source,
                caches
                    .liquid_overlay
                    .entry
                    .as_ref()
                    .is_none_or(|(k, _)| *k != key),
                refracted_key.is_some_and(|r| {
                    caches
                        .liquid_refracted
                        .entry
                        .as_ref()
                        .is_none_or(|(k, _)| *k != r)
                }),
            )
        } else {
            (None, None)
        };
        overlay = caches.liquid_overlay.get_or_render(key, || {
            if asynchronous {
                ready_overlay
            } else {
                liquid_glass::render_static_overlay_slices(dock_h, radius, scale, theme, opacity)
            }
        });
        if let (Some(backdrop), Some(k)) = (source, refracted_key)
            && let Some(band) = caches.liquid_refracted.get_or_render(k, || {
                if asynchronous {
                    ready_refracted
                } else {
                    liquid_glass::build_refracted_band(
                        &backdrop.pixels,
                        backdrop.band_rect,
                        radius,
                        scale,
                        theme,
                        opacity,
                    )
                    .map(Arc::new)
                }
            })
        {
            let rel_x = (backdrop.dock_rect.x - backdrop.band_rect.x)
                .round()
                .clamp(0.0, band.band_w.saturating_sub(dock_w) as f32)
                as u32;
            let cap_w = band.cap_w;
            if dock_w > cap_w.saturating_mul(2) && band.band_h == dock_h {
                let mid_w = dock_w - cap_w * 2;
                let src_mid = Rect::new((rel_x + cap_w) as f32, 0.0, mid_w as f32, dock_h as f32);
                frame.bitmap_region(
                    Arc::clone(&band.straight),
                    src_mid,
                    Transform::from_translate(dock_x + cap_w as f32, dock_y),
                    1.0,
                );
                let caps_key = LiquidCapsKey {
                    generation: backdrop.generation,
                    band_key: k,
                    rel_x,
                    dock_w,
                };
                if let Some((left_cap, right_cap)) = caches
                    .liquid_caps
                    .get_or_render(caps_key, || band.render_caps(rel_x, dock_w))
                {
                    frame.bitmap(left_cap, Transform::from_translate(dock_x, dock_y), 1.0);
                    frame.bitmap(
                        right_cap,
                        Transform::from_translate(dock_x + (dock_w - cap_w) as f32, dock_y),
                        1.0,
                    );
                }
                drew_liquid_refraction = true;
            } else if let Some(full) = band.render_full(rel_x, dock_w) {
                frame.bitmap(
                    Arc::new(full),
                    Transform::from_translate(dock_x, dock_y),
                    1.0,
                );
                drew_liquid_refraction = true;
            }
        }
    }
    if !drew_liquid_refraction {
        let keep_native =
            scene.native_glass && (scene.liquid_backdrop.is_none() || caches.worker.pending());
        if keep_native {
            frame.interactive_dock_backdrop = Some((dock, radius));
        } else {
            let effective_style = configured_style.fallback_without_native_backdrop();
            let tint = scene.palette.dock_background(effective_style, opacity);
            if tint.a > 0 {
                frame.fill_rounded(dock, radius, tint);
            } else {
                frame.interactive_dock_backdrop = Some((dock, radius));
            }
        }
    }

    if configured_style == BackgroundStyle::LiquidGlass {
        if let Some(slices) = overlay {
            let pad = slices.pad as f32;
            let cap_w = slices.cap_w;
            if dock_w > cap_w.saturating_mul(2) {
                let mid_w = (dock_w - cap_w * 2) as f32;
                let mid_src_w = slices.middle.width() as f32;
                frame.bitmap(
                    slices.left,
                    Transform::from_translate(dock_x - pad, dock_y - pad),
                    1.0,
                );
                frame.bitmap(
                    slices.middle,
                    Transform::from_scale(mid_w / mid_src_w.max(1.0), 1.0)
                        .post_translate(dock_x + cap_w as f32, dock_y - pad),
                    1.0,
                );
                frame.bitmap(
                    slices.right,
                    Transform::from_translate(dock_x + (dock_w - cap_w) as f32, dock_y - pad),
                    1.0,
                );
            } else if let Some(exact) =
                liquid_glass::render_static_overlay(dock_w, dock_h, radius, scale, theme, opacity)
            {
                frame.bitmap(
                    Arc::new(exact),
                    Transform::from_translate(dock_x - pad, dock_y - pad),
                    1.0,
                );
            }
        }
        if let Some((glint_x, strength)) = scene.liquid_glint
            && strength > 0.005
        {
            let local_x = ((glint_x - dock_x) / 2.0).round() * 2.0;
            if caches.glint.as_ref().is_none_or(|g| g.key != key) {
                caches.glint = Some(liquid_glass::GlintCache::new(key));
            }
            if let Some((offset_x, glint)) = caches
                .glint
                .as_mut()
                .and_then(|cache| cache.strip(local_x as i32, dock_w))
            {
                frame.bitmap(
                    glint,
                    Transform::from_translate(dock_x + offset_x, dock_y),
                    strength.clamp(0.0, 1.0),
                );
            }
        }
    }

    if scene.geometry.is_empty() {
        draw_empty_state(text, caches, &mut frame, scene, dock);
    } else {
        draw_items(text, caches, start_style, &mut frame, scene);
        draw_drag(text, caches, start_style, &mut frame, scene);
        draw_tooltip(text, caches, &mut frame, scene);
        draw_error(text, caches, &mut frame, scene);
    }
    frame
}

fn animated_icon_rect(base: Rect, animation: IconMotion) -> Rect {
    if (animation.scale - 1.0).abs() > 1e-4 {
        let scale = animation.scale.clamp(0.2, 3.0);
        let width = (base.width * scale).max(1.0);
        let height = (base.height * scale).max(1.0);
        let center = base.center();
        Rect::new(
            center.x - width / 2.0 + animation.offset_x,
            center.y - height / 2.0 + animation.offset_y,
            width,
            height,
        )
    } else {
        base.translate(animation.offset_x, animation.offset_y)
    }
}

fn draw_status_dot(frame: &mut DockFrame, icon: Rect, dpi_scale: f32, color: ThemeColor) {
    let radius = 2.0 * dpi_scale;
    let center = (icon.center().x, icon.bottom() + 5.0 * dpi_scale + radius);
    frame.filled_circle(center, radius, color);
}

fn draw_items(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    start_style: StartMenuStyle,
    frame: &mut DockFrame,
    scene: &DockScene<'_>,
) {
    let scale = scene.metrics.scale;
    let drag_index = scene.drag.filter(|drag| drag.active).map(|drag| drag.index);
    let start = scene.item_offset.min(scene.config.items.len());
    let end = start
        .saturating_add(scene.layout.icons.len())
        .min(scene.config.items.len());
    for (slot, item) in scene.config.items[start..end].iter().enumerate() {
        let global_index = start + slot;
        let Some(base) = scene.layout.icons.get(slot).copied() else {
            break;
        };
        if drag_index == Some(global_index) {
            continue;
        }
        let animation = scene.animations.get(slot).copied().unwrap_or_default();
        let rect = animated_icon_rect(base, animation);
        frame.hit_shape(base, 0.0);
        if scene.state.keyboard_focused && scene.state.keyboard_selected == Some(global_index) {
            let focus_rect = rect.inset(-4.0 * scale);
            let focus_radius = (focus_rect.width * 0.24).max(6.0 * scale);
            frame.fill_rounded(
                focus_rect,
                focus_radius,
                scene.palette.accent.scale_alpha(0.16),
            );
            frame.stroke_rounded(
                focus_rect,
                focus_radius,
                (1.5 * scale).max(1.0),
                scene.palette.accent.scale_alpha(0.88),
            );
        }
        let opacity = 1.0;
        if item.kind == dock_core::ItemKind::Separator {
            draw_separator(frame, rect, scene.palette.dock_separator, scale, opacity);
            continue;
        }
        if animation.glow > 0.001 && item.kind != dock_core::ItemKind::Widget {
            frame.glow(
                rect,
                10.0 * scale,
                scene.palette.motion_accent,
                animation.glow,
            );
        }
        if let Some(ripple) = animation.ripple
            && item.kind != dock_core::ItemKind::Widget
        {
            let alpha = (ripple.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
            frame.stroke_circle(
                (rect.center().x, rect.center().y),
                ripple.radius,
                ripple.width,
                scene.palette.motion_accent.with_alpha(alpha),
            );
        }
        draw_icon(
            text,
            caches,
            start_style,
            frame,
            scene,
            item,
            rect,
            opacity,
            animation,
        );
        if item.kind == dock_core::ItemKind::Widget {
            continue;
        }

        if scene.config.behavior.show_running_indicator {
            if let Some(waiting) = animation.waiting_opacity {
                draw_status_dot(
                    frame,
                    rect,
                    scale,
                    scene.palette.accent.scale_alpha(waiting * 0.8),
                );
            } else if scene.state.is_running(item.id) && animation.running_dot_allowed {
                draw_status_dot(frame, rect, scale, scene.palette.accent);
            }
        }
    }
}

pub(crate) fn draw_separator(
    frame: &mut DockFrame,
    rect: Rect,
    color: ThemeColor,
    scale: f32,
    opacity: f32,
) {
    let width = (1.5 * scale).max(1.0);
    let height = (rect.height * 0.58).max(1.0);
    let x = rect.center().x - width / 2.0;
    let y = rect.center().y - height / 2.0;
    frame.fill_rounded(
        Rect::new(x, y, width, height),
        width / 2.0,
        color.scale_alpha(opacity),
    );
}

pub(crate) fn draw_start_widget(
    frame: &mut DockFrame,
    rect: Rect,
    opacity: f32,
    start_style: StartMenuStyle,
) {
    // Exact geometry from the supplied icons8 SVGs (48×48 viewBox):
    // Windows 11 = four #1976D2 squares; Windows 10 = four #00B0FF
    // slanted panes. No white app tile is drawn.
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    let scale = rect.width / 48.0;
    match start_style {
        StartMenuStyle::Windows10 => {
            let color = ThemeColor::rgba(0, 176, 255, alpha);
            const PANES: [[(f32, f32); 4]; 4] = [
                [
                    (20.0, 25.026),
                    (5.011, 25.0),
                    (5.012, 37.744),
                    (20.0, 39.818),
                ],
                [
                    (22.0, 25.03),
                    (22.0, 40.095),
                    (42.995, 43.0),
                    (43.0, 25.066),
                ],
                [(20.0, 8.256), (5.0, 10.38), (5.014, 23.0), (20.0, 23.0)],
                [(22.0, 7.973), (22.0, 23.0), (42.995, 23.0), (42.995, 5.0)],
            ];
            for pane in PANES {
                let points = [
                    (rect.x + pane[0].0 * scale, rect.y + pane[0].1 * scale),
                    (rect.x + pane[1].0 * scale, rect.y + pane[1].1 * scale),
                    (rect.x + pane[2].0 * scale, rect.y + pane[2].1 * scale),
                    (rect.x + pane[3].0 * scale, rect.y + pane[3].1 * scale),
                ];
                frame.filled_polygon(&points, color);
            }
        }
        StartMenuStyle::Windows11 => {
            let color = ThemeColor::rgba(25, 118, 210, alpha);
            const SQUARES: [(f32, f32, f32, f32); 4] = [
                (6.0, 6.0, 17.0, 17.0),
                (25.042, 6.0, 16.958, 16.958),
                (6.0, 25.0, 17.0, 17.0),
                (25.0, 25.0, 17.0, 17.0),
            ];
            for (x, y, w, h) in SQUARES {
                frame.fill_rounded(
                    Rect::new(rect.x + x * scale, rect.y + y * scale, w * scale, h * scale),
                    0.0,
                    color,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_icon(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    start_style: StartMenuStyle,
    frame: &mut DockFrame,
    scene: &DockScene<'_>,
    item: &DockItem,
    rect: Rect,
    opacity: f32,
    animation: IconMotion,
) {
    if item.kind == dock_core::ItemKind::Widget {
        if let Some(icon) = scene.icons.icon(item) {
            draw_icon_pixmap(
                frame,
                icon,
                rect,
                opacity,
                animation.tilt_x_deg,
                animation.tilt_y_deg,
            );
        } else {
            draw_start_widget(frame, rect, opacity, start_style);
        }
        return;
    }
    if item.kind == dock_core::ItemKind::Separator {
        draw_separator(
            frame,
            rect,
            scene.palette.dock_separator,
            scene.metrics.scale,
            opacity,
        );
        return;
    }
    let unresolved = scene.state.is_unresolved(item.id);
    if let Some(icon) = scene.icons.icon(item) {
        draw_icon_pixmap(
            frame,
            icon,
            rect,
            opacity,
            animation.tilt_x_deg,
            animation.tilt_y_deg,
        );
        if unresolved {
            draw_badge(frame, rect);
        }
    } else {
        // Missing/extracting icons share visually identical bucketed placeholders.
        let size = if rect.width <= 64.0 { 64u32 } else { 96u32 };
        let key = PlaceholderKey {
            kind: item.kind as u8,
            monogram: icons::placeholder_monogram(item),
            color_index: icons::placeholder_color_index(item),
            size,
            unresolved,
        };
        if let Some(pixels) = caches.raster.get_or_render_placeholder(key, || {
            let mut pixels = Pixmap::new(size, size)?;
            icons::draw_placeholder(
                &mut pixels,
                item,
                Rect::new(0.0, 0.0, size as f32, size as f32),
                text,
                unresolved,
            );
            Some(pixels)
        }) {
            draw_icon_pixmap(frame, pixels, rect, 1.0, 0.0, 0.0);
        }
        if opacity < 0.99 {
            frame.fill_rounded(
                rect,
                rect.width * 0.23,
                ThemeColor::rgba(10, 10, 14, ((1.0 - opacity) * 190.0) as u8),
            );
        }
    }
}

fn draw_icon_pixmap(
    frame: &mut DockFrame,
    icon: Arc<Pixmap>,
    rect: Rect,
    opacity: f32,
    tilt_x_deg: f32,
    tilt_y_deg: f32,
) {
    // Preserve aspect ratio for non-square shell icons.
    let scale = (rect.width / icon.width() as f32).min(rect.height / icon.height() as f32);
    let target = Rect::from_center(
        rect.center(),
        icon.width() as f32 * scale,
        icon.height() as f32 * scale,
    );
    let transform =
        painter::bitmap_transform(icon.width(), icon.height(), target, tilt_x_deg, tilt_y_deg);
    frame.bitmap(icon, transform, opacity);
}

fn draw_badge(frame: &mut DockFrame, rect: Rect) {
    let radius = rect.width * 0.11;
    let center = (
        rect.right() - rect.width * 0.16,
        rect.y + rect.height * 0.16,
    );
    frame.filled_circle(center, radius + 1.2, ThemeColor::rgba(20, 20, 24, 190));
    frame.filled_circle(center, radius, ThemeColor::rgb(245, 166, 35));
    let color = ThemeColor::rgba(38, 28, 10, 240);
    frame.line(
        (center.0, center.1 - radius * 0.52),
        (center.0, center.1 + radius * 0.12),
        radius * 0.3,
        color,
    );
    frame.filled_circle((center.0, center.1 + radius * 0.48), radius * 0.16, color);
}

fn draw_drag(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    start_style: StartMenuStyle,
    frame: &mut DockFrame,
    scene: &DockScene<'_>,
) {
    let scale = scene.metrics.scale;
    let Some(drag) = scene.drag else {
        return;
    };
    if !drag.active {
        return;
    }
    let Some(icon) = scene.config.items.get(drag.index) else {
        return;
    };
    if !drag.removing
        && let Some(x) = drag.insertion_x
    {
        let height = scene.metrics.icon * 0.95;
        let y = scene.layout.dock.center().y - height / 2.0;
        let bar = Rect::new(x - 2.0 * scale, y, 4.0 * scale, height);
        frame.fill_rounded(
            Rect::new(x - 7.0 * scale, y, 14.0 * scale, height),
            7.0 * scale,
            scene.palette.accent.scale_alpha(0.22),
        );
        frame.fill_rounded(bar, 2.0 * scale, scene.palette.accent);
    }

    let Some(slot) = drag
        .index
        .checked_sub(scene.item_offset)
        .filter(|&slot| slot < scene.layout.icons.len())
    else {
        return;
    };
    let Some(icon_rect) = scene.layout.icons.get(slot).copied() else {
        return;
    };
    let size = icon_rect.width * 1.06;
    let floating = Rect::new(
        drag.cursor.x - drag.grab_dx * (size / icon_rect.width.max(1.0)),
        drag.cursor.y - size / 2.0 - 4.0 * scale,
        size,
        size,
    );
    frame.shadow(
        floating.translate(0.0, 2.0 * scale),
        size * 0.22,
        10.0 * scale,
        5.0 * scale,
        ThemeColor::rgba(0, 0, 0, 130),
    );
    draw_icon(
        text,
        caches,
        start_style,
        frame,
        scene,
        icon,
        floating,
        if drag.removing { 0.78 } else { 1.0 },
        IconMotion::default(),
    );
    if drag.removing {
        let badge_r = (size * 0.14).max(7.0 * scale);
        let center = (
            floating.right() - badge_r * 0.65,
            floating.top() + badge_r * 0.65,
        );
        frame.filled_circle(
            center,
            badge_r + 1.2 * scale,
            ThemeColor::rgba(16, 16, 20, 200),
        );
        frame.filled_circle(center, badge_r, scene.palette.danger);
        let cross = badge_r * 0.42;
        let stroke = (1.6 * scale).max(1.2);
        let fg = ThemeColor::rgb(255, 255, 255);
        frame.line(
            (center.0 - cross, center.1 - cross),
            (center.0 + cross, center.1 + cross),
            stroke,
            fg,
        );
        frame.line(
            (center.0 + cross, center.1 - cross),
            (center.0 - cross, center.1 + cross),
            stroke,
            fg,
        );
    }
}

/// Tooltip text, augmenting a pinned Recycle Bin with its live item count.
fn tooltip_label(item: &DockItem, bin_count: Option<u64>) -> Cow<'_, str> {
    if dock_core::is_recycle_bin_target(&item.target_path)
        && let Some(count) = bin_count
    {
        return Cow::Owned(if count == 0 {
            format!("{}（空）", item.label())
        } else {
            format!("{}（{count} 项）", item.label())
        });
    }
    Cow::Borrowed(item.label())
}

fn draw_tooltip(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    frame: &mut DockFrame,
    scene: &DockScene<'_>,
) {
    let scale = scene.metrics.scale;
    let progress = scene.tooltip_progress.clamp(0.0, 1.0);
    if progress <= 0.01 || !scene.config.behavior.show_tooltips {
        return;
    }
    let Some(index) = scene.state.tooltip.index else {
        return;
    };
    let Some(item) = scene.config.items.get(index) else {
        return;
    };
    if item.kind == dock_core::ItemKind::Separator {
        return;
    }
    let Some(slot) = index
        .checked_sub(scene.item_offset)
        .filter(|&slot| slot < scene.layout.icons.len())
    else {
        return;
    };
    let Some(icon) = scene.layout.icons.get(slot).copied() else {
        return;
    };
    let font_size = 13.5 * scale;
    let max_text = 260.0 * scale;
    let label = tooltip_label(item, scene.state.recycle_bin_count);
    let (label, measured_width) =
        caches
            .layout
            .get_or_measure(text, &label, max_text, font_size, Weight::Regular);
    let text_width = measured_width.max(1.0);
    let mut bubble = tooltip_rect(icon, text_width, scene.geometry, scene.metrics);
    // Sit above the dock instead of overlapping its top edge by the
    // padding distance.
    bubble.y -= scene.metrics.padding;
    bubble.y = bubble.y.max(scene.metrics.shadow * 0.25);
    bubble.y -= (1.0 - progress) * 6.0 * scale;

    let shadow_alpha = (f32::from(scene.palette.shadow.a) * progress).round() as u8;
    frame.shadow(
        bubble,
        bubble.height / 2.0,
        10.0 * scale,
        3.0 * scale,
        ThemeColor::rgba(
            scene.palette.shadow.r,
            scene.palette.shadow.g,
            scene.palette.shadow.b,
            shadow_alpha,
        ),
    );

    let bg = scene.palette.tooltip_bg.scale_alpha(progress);
    let border = scene.palette.tooltip_border.scale_alpha(progress);
    let text_color = scene.palette.tooltip_text.scale_alpha(progress);
    frame.fill_rounded(bubble, bubble.height / 2.0, bg);
    frame.stroke_rounded(bubble.inset(0.5), bubble.height / 2.0, 1.0, border);

    let arrow_center = icon.center().x.clamp(
        bubble.left() + bubble.height * 0.45,
        bubble.right() - bubble.height * 0.45,
    );
    frame.filled_polygon(
        &[
            (arrow_center - 5.0 * scale, bubble.bottom() - 1.0),
            (arrow_center + 5.0 * scale, bubble.bottom() - 1.0),
            (arrow_center, bubble.bottom() + 4.5 * scale),
        ],
        bg,
    );

    draw_cached_text_centered_with_width(
        text,
        caches,
        frame,
        &label,
        measured_width,
        bubble.center().x,
        bubble.center().y,
        font_size,
        text_color,
        Weight::Regular,
    );
}

fn draw_error(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    frame: &mut DockFrame,
    scene: &DockScene<'_>,
) {
    let scale = scene.metrics.scale;
    let progress = scene.error_progress.clamp(0.0, 1.0);
    if progress <= 0.01 {
        return;
    }
    let Some(message) = scene.error else {
        return;
    };
    let font_size = 12.0 * scale;
    let max_width = scene
        .geometry
        .window
        .width
        .min(420.0 * scale)
        .max(120.0 * scale);
    let (label, measured_width) = caches.layout.get_or_measure(
        text,
        message,
        max_width - 26.0 * scale,
        font_size,
        Weight::Regular,
    );
    let text_width = measured_width.max(40.0);
    let height = 30.0 * scale;
    let width = (text_width + 24.0 * scale)
        .min(scene.geometry.window.width - 2.0 * scene.metrics.shadow)
        .max(80.0 * scale);
    let x = (scene.layout.dock.center().x - width / 2.0).clamp(
        scene.metrics.shadow,
        (scene.geometry.window.width - scene.metrics.shadow - width).max(scene.metrics.shadow),
    );
    let y = scene.layout.dock.top() - 12.0 * scale - height + (1.0 - progress) * 6.0 * scale;
    let bubble = Rect::new(x, y, width, height);

    frame.shadow(
        bubble,
        height / 2.0,
        12.0 * scale,
        4.0 * scale,
        ThemeColor::rgba(0, 0, 0, (120.0 * progress) as u8),
    );
    frame.fill_rounded(
        bubble,
        height / 2.0,
        scene.palette.error_bg.scale_alpha(progress),
    );
    frame.stroke_rounded(
        bubble.inset(0.5),
        height / 2.0,
        1.0,
        scene.palette.error_text.scale_alpha(0.35 * progress),
    );
    draw_cached_text_centered_with_width(
        text,
        caches,
        frame,
        &label,
        measured_width,
        bubble.center().x,
        bubble.center().y,
        font_size,
        scene.palette.error_text.scale_alpha(progress),
        Weight::Regular,
    );
}

fn draw_empty_state(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    frame: &mut DockFrame,
    scene: &DockScene<'_>,
    dock: Rect,
) {
    let scale = scene.metrics.scale;
    let radius = scene.geometry.radius;
    frame.stroke_rounded(
        dock.inset(6.0 * scale),
        (radius - 4.0 * scale).max(2.0),
        1.0,
        scene.palette.empty_border.scale_alpha(0.8),
    );

    let title = "拖入应用或快捷方式";
    let subtitle = "从资源管理器拖到这里";
    let title_size = 14.5 * scale;
    let subtitle_size = 11.5 * scale;
    let title_width = text.measure(title, title_size, Weight::Semibold);
    let subtitle_width = text.measure(subtitle, subtitle_size, Weight::Regular);
    let text_width = title_width.max(subtitle_width).max(1.0);
    let badge = 34.0 * scale;
    let gap = 13.0 * scale;
    let total = badge + gap + text_width;
    let start = dock.center().x - total / 2.0;
    let center_y = dock.center().y;
    let badge_rect = Rect::new(start, center_y - badge / 2.0, badge, badge);

    frame.fill_rounded(
        badge_rect,
        badge * 0.31,
        scene.palette.accent.scale_alpha(0.14),
    );
    frame.stroke_rounded(
        badge_rect.inset(0.5),
        badge * 0.31,
        1.0,
        scene.palette.accent.scale_alpha(0.30),
    );
    let plus_center = badge_rect.center();
    let arm = badge * 0.17;
    let plus_color = scene.palette.accent;
    frame.line(
        (plus_center.x - arm, plus_center.y),
        (plus_center.x + arm, plus_center.y),
        1.8 * scale,
        plus_color,
    );
    frame.line(
        (plus_center.x, plus_center.y - arm),
        (plus_center.x, plus_center.y + arm),
        1.8 * scale,
        plus_color,
    );

    if title_width > 0.0 {
        let text_x = start + badge + gap;
        let title_baseline = text.centered_baseline(center_y - 9.0 * scale, title_size);
        draw_cached_text_with_width(
            text,
            caches,
            frame,
            title,
            Some(title_width),
            text_x,
            title_baseline,
            title_size,
            scene.palette.text.scale_alpha(0.88),
            Weight::Semibold,
        );
        let subtitle_baseline = text.centered_baseline(center_y + 11.0 * scale, subtitle_size);
        draw_cached_text_with_width(
            text,
            caches,
            frame,
            subtitle,
            Some(subtitle_width),
            text_x,
            subtitle_baseline,
            subtitle_size,
            scene.palette.text_faint,
            Weight::Regular,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_cached_text_centered_with_width(
    text_backend: &dyn TextBackend,
    caches: &mut RenderCaches,
    frame: &mut DockFrame,
    text: &str,
    width: f32,
    x: f32,
    y: f32,
    size: f32,
    color: ThemeColor,
    weight: Weight,
) {
    let baseline = text_backend.centered_baseline(y, size);
    draw_cached_text_with_width(
        text_backend,
        caches,
        frame,
        text,
        Some(width),
        x - width / 2.0,
        baseline,
        size,
        color,
        weight,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_cached_text_with_width(
    text_backend: &dyn TextBackend,
    caches: &mut RenderCaches,
    frame: &mut DockFrame,
    text: &str,
    measured_width: Option<f32>,
    x: f32,
    baseline: f32,
    size: f32,
    color: ThemeColor,
    weight: Weight,
) {
    if text.is_empty() || color.a == 0 || !text_backend.is_available() {
        return;
    }
    let color_rgb = [color.r, color.g, color.b];
    // Allow room for glyph overhang and keep baselines on pixel boundaries.
    let pad = size.ceil() as u32;
    if let Some(pixels) =
        caches
            .raster
            .get_or_render_text(text, size.to_bits(), color_rgb, weight, || {
                let width = measured_width
                    .unwrap_or_else(|| text_backend.measure(text, size, weight))
                    .ceil() as u32;
                let mut pixels = Pixmap::new(width + 2 * pad, 3 * pad)?;
                text_backend.draw(
                    &mut pixels,
                    text,
                    pad as f32,
                    (2 * pad) as f32,
                    size,
                    color.with_alpha(255),
                    weight,
                );
                Some(pixels)
            })
    {
        let transform =
            Transform::from_translate(x.round() - pad as f32, baseline.round() - (2 * pad) as f32);
        frame.bitmap(pixels, transform, f32::from(color.a) / 255.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bin_item() -> DockItem {
        DockItem {
            kind: dock_core::ItemKind::Folder,
            display_name: "回收站".into(),
            target_path: dock_core::RECYCLE_BIN_TARGET.into(),
            ..DockItem::default()
        }
    }

    #[test]
    fn tooltip_shows_bin_state_only_when_known() {
        let bin = bin_item();
        assert_eq!(tooltip_label(&bin, None), "回收站");
        assert_eq!(tooltip_label(&bin, Some(0)), "回收站（空）");
        assert_eq!(tooltip_label(&bin, Some(3)), "回收站（3 项）");

        let other = DockItem {
            display_name: "Notepad".into(),
            target_path: "C:\\Windows\\notepad.exe".into(),
            ..DockItem::default()
        };
        assert_eq!(tooltip_label(&other, Some(3)), "Notepad");
    }

    #[test]
    fn widget_draws_custom_bitmap_when_present_and_falls_back_to_vector() {
        use crate::frame::DrawCommand;
        use crate::icons::IconMap;
        use crate::text_backend::NoText;

        let widget = DockItem::widget(1, "开始菜单", "start_menu");
        let config = DockConfig {
            items: vec![widget.clone()],
            ..DockConfig::default()
        };
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::with_items(&config.items, &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0]);
        let state = DockState::default();
        let animations = [IconMotion::default()];
        let mut caches = RenderCaches::default();

        // Fallback vector icon (4 blue squares on Win11).
        let empty = IconMap::new();
        let frame_vec = prepare_dock_frame(
            &NoText,
            &mut caches,
            StartMenuStyle::Windows11,
            &DockScene {
                config: &config,
                metrics: &metrics,
                geometry: &geometry,
                layout: &layout,
                animations: &animations,
                state: &state,
                palette: Palette::dark(),
                icons: &empty,
                tooltip_progress: 0.0,
                item_offset: 0,
                error: None,
                error_progress: 0.0,
                drag: None,
                native_glass: true,
                liquid_glint: None,
                liquid_backdrop: None,
            },
            None,
        );
        assert!(
            !frame_vec
                .commands
                .iter()
                .any(|c| matches!(c, DrawCommand::Bitmap { .. }))
        );

        // Custom bitmap takes precedence.
        let mut custom = IconMap::new();
        custom.insert(widget.id, Pixmap::new(32, 32).expect("pixmap"));
        let frame_img = prepare_dock_frame(
            &NoText,
            &mut caches,
            StartMenuStyle::Windows11,
            &DockScene {
                config: &config,
                metrics: &metrics,
                geometry: &geometry,
                layout: &layout,
                animations: &animations,
                state: &state,
                palette: Palette::dark(),
                icons: &custom,
                tooltip_progress: 0.0,
                item_offset: 0,
                error: None,
                error_progress: 0.0,
                drag: None,
                native_glass: true,
                liquid_glint: None,
                liquid_backdrop: None,
            },
            None,
        );
        assert!(
            frame_img
                .commands
                .iter()
                .any(|c| matches!(c, DrawCommand::Bitmap { .. }))
        );
    }
}
