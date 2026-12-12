//! Dock scene preparation: converts domain state and motion into a `DockFrame`.

use std::sync::Arc;

use dock_core::layout::tooltip_rect;
use dock_core::models::{BackgroundStyle, DockConfig};
use dock_core::theme::{Color as ThemeColor, Palette, ResolvedTheme};
use dock_core::{DockGeometry, DockItem, DockState, FrameLayout, IconMotion, Metrics, Point, Rect};
use tiny_skia::{Pixmap, Transform};

use crate::cache::{GlassMemo, RasterKey, RenderCaches};
use crate::frame::{DockFrame, GradientStop};
use crate::icons::{self, IconSource};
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
    /// Hover backdrop progress in `0..=1`.
    pub hover_progress: f32,
    /// Transient error message.
    pub error: Option<&'a str>,
    /// Error bubble fade progress in `0..=1`.
    pub error_progress: f32,
    /// Drag visual state.
    pub drag: Option<DragVisual>,
    /// When true, a Windows.UI.Composition host-backdrop window paints the
    /// live glass behind the dock.
    pub native_glass: bool,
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

/// Captured pixels behind the dock, plus the capsule rect in their coordinate space.
///
/// The capture region is padded around the capsule so the blur kernel has real
/// neighbours instead of clamped edges.
pub struct RefractiveBackdrop {
    /// Opaque top-down capture, padded around the capsule.
    pub pixels: Arc<Pixmap>,
    /// Capsule rect in `pixels` coordinates.
    pub dock: Rect,
}

pub(crate) fn prepare_dock_frame(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    start_style: StartMenuStyle,
    scene: &DockScene<'_>,
    backdrop: Option<&RefractiveBackdrop>,
) -> DockFrame {
    let width = scene.geometry.window.width.ceil().max(1.0) as u32;
    let height = scene.geometry.window.height.ceil().max(1.0) as u32;
    let mut frame = DockFrame::new(width, height);
    let dock = scene.layout.dock;
    let radius = scene.geometry.radius;
    let margin = 6.0 * scene.metrics.scale;
    frame.hit_shape(dock.inset(-margin), radius + margin);
    let configured_style = scene.config.appearance.background_style;
    let opacity = scene.config.appearance.opacity.clamp(0.0, 1.0);

    let mut refracted = false;
    if configured_style == BackgroundStyle::LiquidGlass
        && opacity > 0.001
        && let Some(backdrop) = backdrop
        && let Some(pixels) = refracted_glass(caches, backdrop, radius, scene, opacity)
    {
        frame.interactive_dock_backdrop = Some((dock, radius));
        frame.bitmap(
            pixels,
            Transform::from_translate(dock.x.round(), dock.y.round()),
            1.0,
        );
        // The angular rim comes from the same cached overlay as every other path,
        // so it is not baked into the per-frame refraction.
        draw_liquid_glass_overlays(
            &mut frame,
            caches,
            dock,
            radius,
            scene.palette.theme,
            scene.metrics.scale,
            opacity,
        );
        refracted = true;
    }

    if !refracted {
        if scene.native_glass {
            frame.interactive_dock_backdrop = Some((dock, radius));
            if configured_style == BackgroundStyle::LiquidGlass {
                draw_liquid_glass_overlays(
                    &mut frame,
                    caches,
                    dock,
                    radius,
                    scene.palette.theme,
                    scene.metrics.scale,
                    opacity,
                );
            }
        } else {
            let effective_style = configured_style.fallback_without_native_backdrop();
            let tint = scene.palette.dock_background(effective_style, opacity);
            if tint.a > 0 {
                frame.fill_rounded(dock, radius, tint);
            } else {
                frame.interactive_dock_backdrop = Some((dock, radius));
            }
            if effective_style == BackgroundStyle::LiquidGlass {
                draw_liquid_glass_overlays(
                    &mut frame,
                    caches,
                    dock,
                    radius,
                    scene.palette.theme,
                    scene.metrics.scale,
                    opacity,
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

/// Refracts the captured backdrop, memoized on content plus geometry.
///
/// The dock captures every frame, so without this the bitmap would be rebuilt and
/// re-uploaded to Direct2D even when nothing behind the dock moved. The key hashes
/// the whole capture: a sampled hash could miss a small change and leave the glass
/// showing stale content.
fn refracted_glass(
    caches: &mut RenderCaches,
    backdrop: &RefractiveBackdrop,
    radius: f32,
    scene: &DockScene<'_>,
    opacity: f32,
) -> Option<Arc<Pixmap>> {
    let theme = scene.palette.theme;
    let scale = scene.metrics.scale;
    let mut key = 0xcbf2_9ce4_8422_2325u64;
    for byte in backdrop.pixels.data() {
        key ^= u64::from(*byte);
        key = key.wrapping_mul(0x0100_0000_01b3);
    }
    let source = backdrop.dock;
    for bits in [
        u64::from(source.x.to_bits()),
        u64::from(source.y.to_bits()),
        u64::from(source.width.to_bits()),
        u64::from(source.height.to_bits()),
        u64::from(radius.to_bits()),
        u64::from(scale.to_bits()),
        u64::from(opacity.to_bits()),
        u64::from(theme as u8),
    ] {
        key ^= bits;
        key = key.wrapping_mul(0x0100_0000_01b3);
    }
    if let Some(memo) = &caches.glass
        && memo.key == key
    {
        return Some(Arc::clone(&memo.pixels));
    }
    let pixels = Arc::new(crate::glass::refract_backdrop(
        (*backdrop.pixels).as_ref(),
        source,
        radius,
        &crate::glass::GlassOptics::default(),
        scale,
        theme,
        opacity,
    )?);
    caches.glass = Some(GlassMemo {
        key,
        pixels: Arc::clone(&pixels),
    });
    Some(pixels)
}

fn draw_liquid_glass_overlays(
    frame: &mut DockFrame,
    caches: &mut RenderCaches,
    dock: Rect,
    radius: f32,
    theme: ResolvedTheme,
    scale: f32,
    opacity: f32,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.001 || dock.width <= 1.0 || dock.height <= 1.0 {
        return;
    }
    draw_glass_sheen(frame, dock, radius, theme, opacity);
    draw_glass_rim(frame, caches, dock, radius, theme, scale, opacity);
}

fn draw_glass_sheen(
    frame: &mut DockFrame,
    dock: Rect,
    radius: f32,
    theme: ResolvedTheme,
    opacity: f32,
) {
    let scale_alpha = |color: ThemeColor| color.scale_alpha(opacity);

    // Sculpted inner lens gloss: crisp overhead sheen fading rapidly through a
    // clear glass interior with a soft refractive bounce along the bottom arc.
    let sheen_stops = match theme {
        ResolvedTheme::Dark => [
            GradientStop::new(0.0, scale_alpha(ThemeColor::rgba(255, 255, 255, 52))),
            GradientStop::new(0.22, scale_alpha(ThemeColor::rgba(255, 255, 255, 12))),
            GradientStop::new(0.62, ThemeColor::TRANSPARENT),
            GradientStop::new(1.0, scale_alpha(ThemeColor::rgba(205, 228, 255, 20))),
        ],
        ResolvedTheme::Light => [
            GradientStop::new(0.0, scale_alpha(ThemeColor::rgba(255, 255, 255, 118))),
            GradientStop::new(0.24, scale_alpha(ThemeColor::rgba(255, 255, 255, 34))),
            GradientStop::new(0.62, scale_alpha(ThemeColor::rgba(255, 255, 255, 6))),
            GradientStop::new(1.0, scale_alpha(ThemeColor::rgba(255, 255, 255, 58))),
        ],
    };
    frame.fill_rounded_vertical_gradient(dock, radius, sheen_stops);
}

fn draw_glass_rim(
    frame: &mut DockFrame,
    caches: &mut RenderCaches,
    dock: Rect,
    radius: f32,
    theme: ResolvedTheme,
    scale: f32,
    opacity: f32,
) {
    // Angular specular rim derived from the bezel normal, replacing the vertical
    // gradient stroke that lit the whole capsule uniformly. Cached by ceil'd size:
    // magnification crosses pixel boundaries in steps, so this is not rebuilt every
    // frame. The translate is rounded because the D2D backend picks nearest-neighbour
    // for integer offsets and would otherwise resample the hairline.
    let width = dock.width.ceil().max(1.0) as u32;
    let height = dock.height.ceil().max(1.0) as u32;
    let key = RasterKey::Glass {
        width,
        height,
        radius: radius.to_bits(),
        theme: theme as u8,
        opacity: opacity.to_bits(),
        scale: scale.to_bits(),
    };
    let overlay = caches.raster.get_or_render(key, || {
        crate::glass::specular_overlay(
            width,
            height,
            radius,
            &crate::glass::GlassOptics::default(),
            scale,
            theme,
            opacity,
        )
    });
    if let Some(pixels) = overlay {
        frame.bitmap(
            pixels,
            Transform::from_translate(dock.x.round(), dock.y.round()),
            1.0,
        );
    }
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
    for (index, item) in scene.config.items.iter().enumerate() {
        let Some(base) = scene.layout.icons.get(index).copied() else {
            break;
        };
        if drag_index == Some(index) {
            continue;
        }
        let animation = scene.animations.get(index).copied().unwrap_or_default();
        let rect = animated_icon_rect(base, animation);
        frame.hit_shape(base, 0.0);
        if scene.state.keyboard_focused && scene.state.keyboard_selected == Some(index) {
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
        if item.kind == dock_core::ItemKind::Widget {
            draw_start_widget(frame, rect, opacity, start_style);
            continue;
        }
        if animation.glow > 0.001 {
            frame.glow(
                rect,
                10.0 * scale,
                scene.palette.motion_accent,
                animation.glow,
            );
        }
        if let Some(ripple) = animation.ripple {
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
        draw_start_widget(frame, rect, opacity, start_style);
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
        // Missing/extracting icons are still reusable textures.
        let key = RasterKey::Placeholder {
            id: item.id,
            kind: item.kind as u8,
            label: item.label().to_owned(),
            path: item.target_path.clone(),
            unresolved,
        };
        if let Some(pixels) = caches.raster.get_or_render(key, || {
            let mut pixels = Pixmap::new(128, 128)?;
            icons::draw_placeholder(
                &mut pixels,
                item,
                Rect::new(0.0, 0.0, 128.0, 128.0),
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

    let Some(icon_rect) = scene.layout.icons.get(drag.index).copied() else {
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
    let Some(icon) = scene.layout.icons.get(index).copied() else {
        return;
    };
    let font_size = 13.5 * scale;
    let max_text = 260.0 * scale;
    let (label, measured_width) =
        caches
            .layout
            .get_or_measure(text, item.label(), max_text, font_size, Weight::Regular);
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
    let key = RasterKey::Text {
        text: text.to_owned(),
        size: size.to_bits(),
        color: color_rgb,
        weight,
    };
    // Allow room for glyph overhang and keep baselines on pixel boundaries.
    let pad = size.ceil() as u32;
    if let Some(pixels) = caches.raster.get_or_render(key, || {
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
    }) {
        let transform =
            Transform::from_translate(x.round() - pad as f32, baseline.round() - (2 * pad) as f32);
        frame.bitmap(pixels, transform, f32::from(color.a) / 255.0);
    }
}
