//! Offline preview helpers: modern wallpaper, acrylic glass, showcase icons, and compositing.
//!
//! The dock foreground is rendered by the same `dock-render` scene pipeline used
//! at runtime, while this module synthesizes the backdrop wallpaper and
//! offscreen HostBackdrop acrylic glass so visual review works without a live
//! desktop session.

pub mod glass;
pub mod icons;
pub mod wallpaper;

use dock_core::Rect;
use dock_core::theme::{Color as ThemeColor, ResolvedTheme};
use tiny_skia::{BlendMode, Color, FilterQuality, Pixmap, PixmapPaint, Transform};

use crate::painter;
use crate::text::Weight;
use crate::text_backend::TextBackend;

pub use glass::{FrostedGlassSpec, blur_menu_backdrop, draw_frosted_backdrop};
pub use icons::{ShowcaseIcon, build_showcase_icons, render_showcase_icon};
pub use wallpaper::generate_wallpaper;

/// Placement coordinates of a dock rendered onto an offline desktop canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrostedDockPlacement {
    /// Window-buffer top-left X coordinate in desktop canvas pixels.
    pub origin_x: i32,
    /// Window-buffer top-left Y coordinate in desktop canvas pixels.
    pub origin_y: i32,
    /// Visible fixed dock capsule rectangle in desktop canvas coordinates.
    pub dock_rect: Rect,
}

/// Generates a modern aurora-silk desktop wallpaper.
#[must_use]
pub fn wallpaper(width: u32, height: u32, theme: ResolvedTheme) -> Option<Pixmap> {
    generate_wallpaper(width, height, theme)
}

/// Composites a rendered dock onto a generated wallpaper, centered at the
/// bottom edge with a comfortable margin.
#[must_use]
pub fn desktop_with_dock(
    dock: &Pixmap,
    theme: ResolvedTheme,
    width: u32,
    height: u32,
    bottom_margin: u32,
) -> Option<Pixmap> {
    let mut desktop = wallpaper(width, height, theme)?;
    let x = ((width as i64 - dock.width() as i64) / 2).max(0) as i32;
    let y = (height as i64 - dock.height() as i64 - bottom_margin as i64).max(0) as i32;
    let paint = PixmapPaint::default();
    desktop.draw_pixmap(x, y, dock.as_ref(), &paint, Transform::identity(), None);
    Some(desktop)
}

/// Composes a live-matched dock foreground (`native_glass: true`) over a
/// caller-supplied desktop wallpaper and offscreen HostBackdrop capsule.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compose_frosted_dock_over(
    mut desktop: Pixmap,
    bottom_margin: u32,
    theme: ResolvedTheme,
    opacity: f32,
    scale: f32,
    dock_base: Rect,
    radius: f32,
    dock_foreground: &Pixmap,
) -> (Pixmap, FrostedDockPlacement) {
    let placement =
        placement_for_dock_base(desktop.width(), desktop.height(), bottom_margin, dock_base);
    draw_frosted_backdrop(
        &mut desktop,
        placement.dock_rect,
        radius,
        FrostedGlassSpec {
            theme,
            opacity,
            scale,
        },
    );
    overlay(
        &mut desktop,
        dock_foreground,
        placement.origin_x,
        placement.origin_y,
    );
    (desktop, placement)
}

/// Composes a live-matched dock foreground (`native_glass: true`) over a modern
/// wallpaper and offscreen HostBackdrop frosted-glass capsule anchored to `dock_base`.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compose_frosted_dock(
    canvas_w: u32,
    canvas_h: u32,
    bottom_margin: u32,
    theme: ResolvedTheme,
    opacity: f32,
    scale: f32,
    dock_base: Rect,
    radius: f32,
    dock_foreground: &Pixmap,
) -> Option<(Pixmap, FrostedDockPlacement)> {
    let desktop = wallpaper(canvas_w, canvas_h, theme)?;
    Some(compose_frosted_dock_over(
        desktop,
        bottom_margin,
        theme,
        opacity,
        scale,
        dock_base,
        radius,
        dock_foreground,
    ))
}

/// Composes a non-glass fallback dock foreground (`frosted_glass: false`) onto a
/// caller-supplied wallpaper using `dock_base` bottom alignment.
#[must_use]
pub fn compose_fallback_dock_over(
    mut desktop: Pixmap,
    bottom_margin: u32,
    dock_base: Rect,
    dock_foreground: &Pixmap,
) -> (Pixmap, FrostedDockPlacement) {
    let placement =
        placement_for_dock_base(desktop.width(), desktop.height(), bottom_margin, dock_base);
    overlay(
        &mut desktop,
        dock_foreground,
        placement.origin_x,
        placement.origin_y,
    );
    (desktop, placement)
}

/// Composes a non-glass fallback dock foreground (`frosted_glass: false`) onto a
/// generated wallpaper using the exact same `dock_base` bottom alignment.
#[must_use]
pub fn compose_fallback_dock(
    canvas_w: u32,
    canvas_h: u32,
    bottom_margin: u32,
    theme: ResolvedTheme,
    dock_base: Rect,
    dock_foreground: &Pixmap,
) -> Option<(Pixmap, FrostedDockPlacement)> {
    let desktop = wallpaper(canvas_w, canvas_h, theme)?;
    Some(compose_fallback_dock_over(
        desktop,
        bottom_margin,
        dock_base,
        dock_foreground,
    ))
}

/// Computes the desktop placement so `dock_base` sits horizontally centered and
/// `bottom_margin` pixels above the bottom edge of the canvas.
#[must_use]
pub fn placement_for_dock_base(
    canvas_w: u32,
    canvas_h: u32,
    bottom_margin: u32,
    dock_base: Rect,
) -> FrostedDockPlacement {
    let dock_canvas_x = ((canvas_w as f32 - dock_base.width) / 2.0).round();
    let dock_canvas_y = (canvas_h as f32 - bottom_margin as f32 - dock_base.height).round();
    let origin_x = (dock_canvas_x - dock_base.x).round() as i32;
    let origin_y = (dock_canvas_y - dock_base.y).round() as i32;
    FrostedDockPlacement {
        origin_x,
        origin_y,
        dock_rect: Rect::new(
            dock_canvas_x,
            dock_canvas_y,
            dock_base.width,
            dock_base.height,
        ),
    }
}

/// Applies subtle backdrop blurring under a context menu bubble and overlays
/// `menu_pixmap` at `(origin_x, origin_y)` on `desktop`.
pub fn composite_menu_with_glass(
    desktop: &mut Pixmap,
    menu_pixmap: &Pixmap,
    bubble_in_menu: Rect,
    radius: f32,
    origin_x: i32,
    origin_y: i32,
    scale: f32,
) {
    let canvas_bubble = bubble_in_menu.translate(origin_x as f32, origin_y as f32);
    blur_menu_backdrop(desktop, canvas_bubble, radius, scale);
    overlay(desktop, menu_pixmap, origin_x, origin_y);
}

/// Draws a minimal frosted pill badge in the top-left corner of motion showcase frames.
pub fn draw_stage_badge(
    desktop: &mut Pixmap,
    text: &dyn TextBackend,
    category: &str,
    title: &str,
    theme: ResolvedTheme,
    accent: ThemeColor,
    scale: f32,
) {
    let scale = scale.clamp(0.5, 4.0);
    let pad_x = 14.0 * scale;
    let dot_r = 4.0 * scale;
    let dot_gap = 8.0 * scale;
    let sep_gap = 16.0 * scale;
    let cat_size = 11.5 * scale;
    let title_size = 13.0 * scale;

    let cat_w = text.measure(category, cat_size, Weight::Semibold);
    let title_w = text.measure(title, title_size, Weight::Regular);
    let badge_h = 30.0 * scale;
    let badge_w =
        (pad_x * 2.0 + dot_r * 2.0 + dot_gap + cat_w + sep_gap + title_w).max(120.0 * scale);
    let rect = Rect::new(22.0 * scale, 18.0 * scale, badge_w, badge_h);
    let radius = badge_h / 2.0;

    let (bg, border, sep_color, cat_color, title_color) = match theme {
        ResolvedTheme::Dark => (
            Color::from_rgba8(18, 24, 42, 192),
            Color::from_rgba8(255, 255, 255, 42),
            Color::from_rgba8(255, 255, 255, 48),
            ThemeColor::rgba(165, 180, 208, 225),
            ThemeColor::rgba(245, 247, 252, 248),
        ),
        ResolvedTheme::Light => (
            Color::from_rgba8(255, 255, 255, 214),
            Color::from_rgba8(15, 23, 42, 24),
            Color::from_rgba8(15, 23, 42, 36),
            ThemeColor::rgba(82, 92, 112, 225),
            ThemeColor::rgba(20, 26, 40, 248),
        ),
    };
    crate::shadow::shadow(
        desktop,
        rect,
        radius,
        12.0 * scale,
        4.0 * scale,
        ThemeColor::rgba(0, 0, 0, if theme == ResolvedTheme::Dark { 84 } else { 28 }),
    );
    painter::fill_rounded(desktop, rect, radius, bg);
    painter::stroke_rounded(
        desktop,
        rect.inset(0.5 * scale),
        (radius - 0.5 * scale).max(0.0),
        1.0 * scale,
        border,
    );

    let dot_cx = rect.left() + pad_x + dot_r;
    painter::filled_circle(
        desktop,
        (dot_cx, rect.center().y),
        dot_r,
        painter::color(accent),
    );

    let cat_x = dot_cx + dot_r + dot_gap;
    let cat_base = text.centered_baseline(rect.center().y, cat_size);
    text.draw(
        desktop,
        category,
        cat_x,
        cat_base,
        cat_size,
        cat_color,
        Weight::Semibold,
    );

    let sep_x = cat_x + cat_w + sep_gap * 0.5;
    painter::line(
        desktop,
        (sep_x, rect.center().y - 6.0 * scale),
        (sep_x, rect.center().y + 6.0 * scale),
        1.0 * scale,
        sep_color,
    );

    let title_x = cat_x + cat_w + sep_gap;
    let title_base = text.centered_baseline(rect.center().y, title_size);
    text.draw(
        desktop,
        title,
        title_x,
        title_base,
        title_size,
        title_color,
        Weight::Regular,
    );
}

/// Crops a rectangular region from `source`, clamping safely to image bounds.
#[must_use]
pub fn crop_pixmap(source: &Pixmap, x: i32, y: i32, width: u32, height: u32) -> Option<Pixmap> {
    let sx = x.max(0);
    let sy = y.max(0);
    let width = width.min(source.width().saturating_sub(sx as u32)).max(1);
    let height = height.min(source.height().saturating_sub(sy as u32)).max(1);
    let mut cropped = Pixmap::new(width, height)?;
    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Nearest,
    };
    cropped.draw_pixmap(
        -sx,
        -sy,
        source.as_ref(),
        &paint,
        Transform::identity(),
        None,
    );
    Some(cropped)
}

/// Draws a rendered layer over a desktop image at a pixel position.
pub fn overlay(desktop: &mut Pixmap, layer: &Pixmap, x: i32, y: i32) {
    let paint = PixmapPaint::default();
    desktop.draw_pixmap(x, y, layer.as_ref(), &paint, Transform::identity(), None);
}

/// Helper for previews that need a solid tinted panel behind the dock.
pub fn tint_rect(pixmap: &mut Pixmap, rect: Rect, color: Color) {
    painter::fill_rounded(pixmap, rect, 24.0, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_has_size_and_variation() {
        let pixmap = wallpaper(320, 200, ResolvedTheme::Dark).expect("wallpaper");
        assert_eq!(pixmap.width(), 320);
        assert_eq!(pixmap.height(), 200);
        let first = pixmap.pixel(0, 0).expect("pixel");
        let center = pixmap.pixel(160, 140).expect("pixel");
        assert_ne!(first, center);
    }

    #[test]
    fn composite_keeps_dock_pixels() {
        let mut dock = Pixmap::new(40, 20).expect("dock");
        dock.fill(Color::from_rgba8(255, 0, 0, 255));
        let desktop =
            desktop_with_dock(&dock, ResolvedTheme::Light, 200, 120, 10).expect("desktop");
        let x = 80;
        let y = 120 - 20 - 10;
        let pixel = desktop.pixel(x, y as u32).expect("pixel");
        assert_eq!(pixel.red(), 255);
    }

    #[test]
    fn compose_frosted_dock_places_fixed_base_and_preserves_foreground() {
        let dock_base = Rect::new(20.0, 40.0, 200.0, 60.0);
        let mut fg = Pixmap::new(240, 120).expect("fg");
        painter::fill_rounded(
            &mut fg,
            Rect::new(40.0, 50.0, 40.0, 40.0),
            8.0,
            Color::from_rgba8(0, 255, 128, 255),
        );
        let (desktop, placement) = compose_frosted_dock(
            400,
            200,
            20,
            ResolvedTheme::Dark,
            0.78,
            1.0,
            dock_base,
            18.0,
            &fg,
        )
        .expect("compose");
        assert_eq!(placement.dock_rect, Rect::new(100.0, 120.0, 200.0, 60.0));
        let sample = desktop.pixel(140, 150).expect("fg pixel");
        assert!(sample.green() > 230);
    }

    #[test]
    fn crop_pixmap_clamps_safely() {
        let src = wallpaper(100, 80, ResolvedTheme::Dark).expect("src");
        let cropped = crop_pixmap(&src, 60, 50, 100, 100).expect("crop");
        assert_eq!(cropped.width(), 40);
        assert_eq!(cropped.height(), 30);
    }
}
