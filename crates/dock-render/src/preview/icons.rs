//! Modern self-drawn 256px squircle showcase vector icons for offline previews.

use dock_core::Color as ThemeColor;
use dock_core::Rect;
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, Path,
    PathBuilder, Pixmap, Point, PremultipliedColorU8, RadialGradient, Shader, SpreadMode, Stroke,
    Transform,
};

use crate::icons::IconMap;
use crate::painter;
use crate::shadow;

/// Built-in modern showcase icon variants used by offline previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShowcaseIcon {
    /// Layered Fluent amber folder.
    Files,
    /// Aurora compass web browser.
    Browser,
    /// Obsidian terminal with glowing prompt.
    Terminal,
    /// Indigo-cyan code editor with geometric brackets.
    Code,
    /// Warm ivory notes sheet with amber header.
    Notes,
    /// Coral-magenta gradient music player.
    Music,
    /// Pearl-white translucent flower photos app.
    Photos,
    /// Brushed titanium gear settings icon.
    Settings,
}

impl ShowcaseIcon {
    /// All showcase icon variants in dock display order.
    pub const ALL: [Self; 8] = [
        Self::Files,
        Self::Browser,
        Self::Terminal,
        Self::Code,
        Self::Notes,
        Self::Music,
        Self::Photos,
        Self::Settings,
    ];
}

/// Builds an [`IconMap`] containing rendered modern showcase icons for `(item_id, kind)` pairs.
#[must_use]
pub fn build_showcase_icons(entries: &[(u32, ShowcaseIcon)], size: u32) -> IconMap {
    let mut map = IconMap::new();
    map.set_capacity(entries.len().max(16));
    for &(id, kind) in entries {
        if let Some(pixmap) = render_showcase_icon(kind, size) {
            map.insert(id, pixmap);
        }
    }
    map
}

/// Renders one modern showcase vector icon into a `size × size` transparent premultiplied pixmap.
#[must_use]
pub fn render_showcase_icon(kind: ShowcaseIcon, size: u32) -> Option<Pixmap> {
    if size < 16 {
        return None;
    }
    let mut pixmap = Pixmap::new(size, size)?;
    let s = size as f32 / 256.0;
    match kind {
        ShowcaseIcon::Files => draw_files(&mut pixmap, s),
        ShowcaseIcon::Browser => draw_browser(&mut pixmap, s),
        ShowcaseIcon::Terminal => draw_terminal(&mut pixmap, s),
        ShowcaseIcon::Code => draw_code(&mut pixmap, s),
        ShowcaseIcon::Notes => draw_notes(&mut pixmap, s),
        ShowcaseIcon::Music => draw_music(&mut pixmap, s),
        ShowcaseIcon::Photos => draw_photos(&mut pixmap, s),
        ShowcaseIcon::Settings => draw_settings(&mut pixmap, s),
    }
    Some(pixmap)
}

fn tile_rect(s: f32) -> Rect {
    Rect::new(16.0 * s, 16.0 * s, 224.0 * s, 224.0 * s)
}

fn tile_radius(s: f32) -> f32 {
    52.0 * s
}

fn draw_squircle_tile(
    pixmap: &mut Pixmap,
    s: f32,
    start_color: Color,
    end_color: Color,
    diagonal: bool,
    dark_surface: bool,
) {
    let rect = tile_rect(s);
    let radius = tile_radius(s);

    shadow::shadow(
        pixmap,
        rect,
        radius,
        10.0 * s,
        4.0 * s,
        ThemeColor::rgba(0, 0, 0, if dark_surface { 72 } else { 44 }),
    );

    let (p0, p1) = if diagonal {
        (
            Point::from_xy(rect.left(), rect.top()),
            Point::from_xy(rect.right(), rect.bottom()),
        )
    } else {
        (
            Point::from_xy(rect.center().x, rect.top()),
            Point::from_xy(rect.center().x, rect.bottom()),
        )
    };
    if let Some(path) = painter::rounded_rect_path(rect, radius) {
        let shader = LinearGradient::new(
            p0,
            p1,
            vec![
                GradientStop::new(0.0, start_color),
                GradientStop::new(1.0, end_color),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap_or(Shader::SolidColor(start_color));
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // Soft glass highlight across the upper portion, clipped cleanly inside the tile.
    let sheen_alpha = if dark_surface { 34 } else { 110 };
    if let Some(mut sheen) = Pixmap::new(pixmap.width(), pixmap.height()) {
        let sheen_rect = Rect::new(rect.x, rect.y, rect.width, rect.height * 0.45);
        painter::fill_rounded_vertical(
            &mut sheen,
            sheen_rect,
            radius,
            Color::from_rgba8(255, 255, 255, sheen_alpha),
            Color::from_rgba8(255, 255, 255, 0),
        );
        clip_and_blit(pixmap, &mut sheen, rect, radius);
    }

    // Crisp inner rim highlight and subtle outer border.
    painter::stroke_rounded(
        pixmap,
        rect.inset(1.25 * s),
        (radius - 1.25 * s).max(0.0),
        1.5 * s,
        Color::from_rgba8(255, 255, 255, if dark_surface { 44 } else { 210 }),
    );
    if !dark_surface {
        painter::stroke_rounded(
            pixmap,
            rect.inset(0.5 * s),
            (radius - 0.5 * s).max(0.0),
            1.0 * s,
            Color::from_rgba8(15, 23, 42, 24),
        );
    }
}

fn clip_and_blit(dst: &mut Pixmap, layer: &mut Pixmap, clip_rect: Rect, radius: f32) {
    let Some(mut mask) = Mask::new(dst.width(), dst.height()) else {
        return;
    };
    if let Some(path) = painter::rounded_rect_path(clip_rect, radius) {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
    let mask_data = mask.data();
    for (pixel, &alpha) in layer.pixels_mut().iter_mut().zip(mask_data.iter()) {
        if alpha == 0 {
            *pixel = PremultipliedColorU8::TRANSPARENT;
            continue;
        }
        if alpha == 255 {
            continue;
        }
        let a = u16::from(alpha);
        let out_a = ((u16::from(pixel.alpha()) * a + 127) / 255) as u8;
        let out_r = ((u16::from(pixel.red()) * a + 127) / 255).min(u16::from(out_a)) as u8;
        let out_g = ((u16::from(pixel.green()) * a + 127) / 255).min(u16::from(out_a)) as u8;
        let out_b = ((u16::from(pixel.blue()) * a + 127) / 255).min(u16::from(out_a)) as u8;
        *pixel = PremultipliedColorU8::from_rgba(out_r, out_g, out_b, out_a)
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
    let paint = tiny_skia::PixmapPaint {
        opacity: 1.0,
        blend_mode: BlendMode::SourceOver,
        quality: tiny_skia::FilterQuality::Nearest,
    };
    dst.draw_pixmap(0, 0, layer.as_ref(), &paint, Transform::identity(), None);
}

fn stroke_round_polyline(
    pixmap: &mut Pixmap,
    points: &[(f32, f32)],
    width: f32,
    color: Color,
    close: bool,
) {
    if points.len() < 2 {
        return;
    }
    let mut builder = PathBuilder::new();
    builder.move_to(points[0].0, points[0].1);
    for &(x, y) in &points[1..] {
        builder.line_to(x, y);
    }
    if close {
        builder.close();
    }
    if let Some(path) = builder.finish() {
        let paint = Paint {
            shader: Shader::SolidColor(color),
            anti_alias: true,
            ..Paint::default()
        };
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_files(pixmap: &mut Pixmap, s: f32) {
    let back_rect = Rect::new(22.0 * s, 56.0 * s, 212.0 * s, 158.0 * s);
    let tab_rect = Rect::new(22.0 * s, 38.0 * s, 96.0 * s, 46.0 * s);
    let front_rect = Rect::new(22.0 * s, 84.0 * s, 212.0 * s, 134.0 * s);

    // Subtle ground shadow under the folder.
    shadow::shadow(
        pixmap,
        front_rect,
        24.0 * s,
        12.0 * s,
        5.0 * s,
        ThemeColor::rgba(0, 0, 0, 74),
    );

    // Folder back flap + left tab.
    painter::fill_rounded_vertical(
        pixmap,
        tab_rect,
        14.0 * s,
        Color::from_rgba8(245, 158, 11, 255),
        Color::from_rgba8(217, 119, 6, 255),
    );
    painter::fill_rounded_vertical(
        pixmap,
        back_rect,
        24.0 * s,
        Color::from_rgba8(245, 158, 11, 255),
        Color::from_rgba8(180, 83, 9, 255),
    );
    painter::stroke_rounded(
        pixmap,
        tab_rect.inset(0.8 * s),
        13.2 * s,
        1.4 * s,
        Color::from_rgba8(255, 251, 235, 90),
    );

    // Clean document sheet peeking above the front cover.
    let paper = Rect::new(36.0 * s, 70.0 * s, 184.0 * s, 54.0 * s);
    painter::fill_rounded_vertical(
        pixmap,
        paper,
        12.0 * s,
        Color::from_rgba8(255, 255, 255, 250),
        Color::from_rgba8(226, 232, 240, 250),
    );

    // Front cover with warm diagonal amber-gold gradient.
    if let Some(path) = painter::rounded_rect_path(front_rect, 24.0 * s) {
        let shader = LinearGradient::new(
            Point::from_xy(front_rect.left(), front_rect.top()),
            Point::from_xy(front_rect.right(), front_rect.bottom()),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(254, 240, 138, 255)),
                GradientStop::new(0.38, Color::from_rgba8(251, 191, 36, 255)),
                GradientStop::new(1.0, Color::from_rgba8(234, 88, 12, 255)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap_or(Shader::SolidColor(Color::from_rgba8(251, 191, 36, 255)));
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // Top rim reflection + recessed handle bar detail.
    painter::stroke_rounded(
        pixmap,
        front_rect.inset(1.2 * s),
        22.8 * s,
        1.5 * s,
        Color::from_rgba8(255, 255, 255, 135),
    );
    let pocket = Rect::new(92.0 * s, 174.0 * s, 72.0 * s, 11.0 * s);
    painter::fill_rounded(pixmap, pocket, 5.5 * s, Color::from_rgba8(154, 52, 18, 86));
    painter::fill_rounded(
        pixmap,
        Rect::new(92.0 * s, 175.5 * s, 72.0 * s, 9.5 * s),
        4.75 * s,
        Color::from_rgba8(255, 251, 235, 92),
    );
}

fn draw_browser(pixmap: &mut Pixmap, s: f32) {
    // Freeform vibrant ocean-compass globe (matches modern Windows browser icons).
    let cx = 128.0 * s;
    let cy = 128.0 * s;
    let orb_r = 104.0 * s;

    shadow::shadow(
        pixmap,
        Rect::new(cx - orb_r, cy - orb_r, orb_r * 2.0, orb_r * 2.0),
        orb_r,
        12.0 * s,
        5.0 * s,
        ThemeColor::rgba(15, 23, 42, 74),
    );

    // Aurora ocean-to-indigo gradient orb.
    let mut orb_builder = PathBuilder::new();
    orb_builder.push_circle(cx, cy, orb_r);
    if let Some(orb_path) = orb_builder.finish() {
        let shader = LinearGradient::new(
            Point::from_xy(cx - orb_r, cy - orb_r),
            Point::from_xy(cx + orb_r, cy + orb_r),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(56, 224, 198, 255)),
                GradientStop::new(0.48, Color::from_rgba8(37, 99, 235, 255)),
                GradientStop::new(1.0, Color::from_rgba8(99, 102, 241, 255)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap_or(Shader::SolidColor(Color::from_rgba8(37, 99, 235, 255)));
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            &orb_path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // Crisp outer rim + inner orbital dial ring.
    painter::stroke_circle(
        pixmap,
        (cx, cy),
        81.0 * s,
        2.5 * s,
        Color::from_rgba8(255, 255, 255, 82),
    );
    painter::stroke_circle(
        pixmap,
        (cx, cy),
        orb_r - 1.5 * s,
        2.0 * s,
        Color::from_rgba8(255, 255, 255, 145),
    );

    // 45-degree compass needle (north coral-red, south crisp pearl-white).
    let d = std::f32::consts::FRAC_1_SQRT_2;
    let tip = 72.0 * s;
    let waist = 20.0 * s;
    let n_tip = (cx + tip * d, cy - tip * d);
    let s_tip = (cx - tip * d, cy + tip * d);
    let left_w = (cx - waist * d, cy - waist * d);
    let right_w = (cx + waist * d, cy + waist * d);

    painter::filled_polygon(
        pixmap,
        &[
            (n_tip.0, n_tip.1 + 3.0 * s),
            (right_w.0, right_w.1 + 3.0 * s),
            (s_tip.0, s_tip.1 + 3.0 * s),
            (left_w.0, left_w.1 + 3.0 * s),
        ],
        Color::from_rgba8(15, 23, 42, 48),
    );
    painter::filled_polygon(
        pixmap,
        &[n_tip, right_w, left_w],
        Color::from_rgba8(244, 63, 94, 255),
    );
    painter::filled_polygon(
        pixmap,
        &[n_tip, right_w, (cx, cy)],
        Color::from_rgba8(251, 113, 133, 255),
    );
    painter::filled_polygon(
        pixmap,
        &[s_tip, left_w, right_w],
        Color::from_rgba8(255, 255, 255, 255),
    );
    painter::filled_polygon(
        pixmap,
        &[s_tip, (cx, cy), right_w],
        Color::from_rgba8(226, 232, 240, 255),
    );
    painter::filled_circle(
        pixmap,
        (cx, cy),
        6.5 * s,
        Color::from_rgba8(30, 41, 59, 255),
    );
    painter::filled_circle(
        pixmap,
        (cx, cy),
        3.2 * s,
        Color::from_rgba8(255, 255, 255, 255),
    );
}

fn draw_terminal(pixmap: &mut Pixmap, s: f32) {
    draw_squircle_tile(
        pixmap,
        s,
        Color::from_rgba8(30, 41, 59, 255),
        Color::from_rgba8(10, 15, 28, 255),
        true,
        true,
    );

    // Subtle emerald glow under the prompt inside the obsidian tile.
    let center = Point::from_xy(98.0 * s, 126.0 * s);
    if let Some(shader) = RadialGradient::new(
        center,
        0.0,
        center,
        94.0 * s,
        vec![
            GradientStop::new(0.0, Color::from_rgba8(52, 211, 153, 56)),
            GradientStop::new(1.0, Color::from_rgba8(52, 211, 153, 0)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) && let Some(rect) = painter::rect(tile_rect(s).inset(8.0 * s))
    {
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }

    // Crisp `>_` prompt glyph.
    let chevron = [
        (66.0 * s, 88.0 * s),
        (112.0 * s, 126.0 * s),
        (66.0 * s, 164.0 * s),
    ];
    stroke_round_polyline(
        pixmap,
        &chevron,
        24.0 * s,
        Color::from_rgba8(52, 211, 153, 64),
        false,
    );
    stroke_round_polyline(
        pixmap,
        &chevron,
        17.5 * s,
        Color::from_rgba8(52, 211, 153, 255),
        false,
    );

    let cursor_bar = [(130.0 * s, 166.0 * s), (188.0 * s, 166.0 * s)];
    stroke_round_polyline(
        pixmap,
        &cursor_bar,
        17.5 * s,
        Color::from_rgba8(241, 245, 249, 250),
        false,
    );
}

fn draw_code(pixmap: &mut Pixmap, s: f32) {
    draw_squircle_tile(
        pixmap,
        s,
        Color::from_rgba8(30, 64, 175, 255),
        Color::from_rgba8(6, 182, 212, 255),
        true,
        true,
    );

    // Subtle deep shadow beneath the `</>` glyphs.
    let left = [
        (90.0 * s, 94.0 * s),
        (54.0 * s, 128.0 * s),
        (90.0 * s, 162.0 * s),
    ];
    let right = [
        (166.0 * s, 94.0 * s),
        (202.0 * s, 128.0 * s),
        (166.0 * s, 162.0 * s),
    ];
    let slash = [(141.0 * s, 82.0 * s), (115.0 * s, 174.0 * s)];

    let shadow_shift = |pts: &[(f32, f32)]| -> Vec<(f32, f32)> {
        pts.iter().map(|&(x, y)| (x, y + 4.0 * s)).collect()
    };
    stroke_round_polyline(
        pixmap,
        &shadow_shift(&left),
        17.0 * s,
        Color::from_rgba8(15, 23, 42, 68),
        false,
    );
    stroke_round_polyline(
        pixmap,
        &shadow_shift(&right),
        17.0 * s,
        Color::from_rgba8(15, 23, 42, 68),
        false,
    );
    stroke_round_polyline(
        pixmap,
        &shadow_shift(&slash),
        16.0 * s,
        Color::from_rgba8(15, 23, 42, 68),
        false,
    );

    stroke_round_polyline(
        pixmap,
        &left,
        16.5 * s,
        Color::from_rgba8(255, 255, 255, 250),
        false,
    );
    stroke_round_polyline(
        pixmap,
        &right,
        16.5 * s,
        Color::from_rgba8(255, 255, 255, 250),
        false,
    );
    stroke_round_polyline(
        pixmap,
        &slash,
        15.5 * s,
        Color::from_rgba8(165, 243, 252, 245),
        false,
    );
}

fn draw_notes(pixmap: &mut Pixmap, s: f32) {
    draw_squircle_tile(
        pixmap,
        s,
        Color::from_rgba8(255, 255, 255, 255),
        Color::from_rgba8(245, 242, 235, 255),
        false,
        false,
    );

    let rect = tile_rect(s);
    let radius = tile_radius(s);

    // Warm golden header clipped smoothly into the top of the ivory squircle.
    if let Some(mut header_layer) = Pixmap::new(pixmap.width(), pixmap.height()) {
        let header_rect = Rect::new(rect.x, rect.y, rect.width, 62.0 * s);
        painter::fill_rounded_vertical(
            &mut header_layer,
            header_rect,
            0.0,
            Color::from_rgba8(251, 191, 36, 255),
            Color::from_rgba8(245, 158, 11, 255),
        );
        clip_and_blit(pixmap, &mut header_layer, rect, radius);
    }

    // Re-draw crisp top rim over the header band.
    painter::stroke_rounded(
        pixmap,
        rect.inset(1.25 * s),
        (radius - 1.25 * s).max(0.0),
        1.5 * s,
        Color::from_rgba8(255, 255, 255, 185),
    );
    painter::stroke_rounded(
        pixmap,
        rect.inset(0.5 * s),
        (radius - 0.5 * s).max(0.0),
        1.0 * s,
        Color::from_rgba8(15, 23, 42, 24),
    );

    // Subtle ruled lines and neat note pills.
    painter::line(
        pixmap,
        (rect.left() + 18.0 * s, 78.0 * s),
        (rect.right() - 18.0 * s, 78.0 * s),
        2.0 * s,
        Color::from_rgba8(217, 119, 6, 48),
    );

    let lines = [
        (
            56.0 * s,
            108.0 * s,
            144.0 * s,
            Color::from_rgba8(148, 163, 184, 210),
        ),
        (
            56.0 * s,
            142.0 * s,
            122.0 * s,
            Color::from_rgba8(203, 213, 225, 240),
        ),
        (
            56.0 * s,
            176.0 * s,
            96.0 * s,
            Color::from_rgba8(203, 213, 225, 240),
        ),
    ];
    for (x, y, width, color) in lines {
        painter::fill_rounded(pixmap, Rect::new(x, y, width, 12.0 * s), 6.0 * s, color);
    }
    // Small teal accent tag at bottom-right.
    painter::filled_circle(
        pixmap,
        (190.0 * s, 182.0 * s),
        13.0 * s,
        Color::from_rgba8(20, 184, 166, 230),
    );
}

fn draw_music(pixmap: &mut Pixmap, s: f32) {
    draw_squircle_tile(
        pixmap,
        s,
        Color::from_rgba8(236, 72, 153, 255),
        Color::from_rgba8(249, 115, 22, 255),
        true,
        true,
    );

    // Beamed eighth-note pair drawn cleanly in white with a subtle soft shadow.
    for &(dx, dy, color) in &[
        (0.0, 4.0 * s, Color::from_rgba8(120, 20, 50, 72)),
        (0.0, 0.0, Color::from_rgba8(255, 255, 255, 250)),
    ] {
        // Two tilted oval note heads.
        fill_tilted_ellipse(
            pixmap,
            82.0 * s + dx,
            172.0 * s + dy,
            24.0 * s,
            17.0 * s,
            -0.35,
            color,
        );
        fill_tilted_ellipse(
            pixmap,
            156.0 * s + dx,
            156.0 * s + dy,
            24.0 * s,
            17.0 * s,
            -0.35,
            color,
        );

        // Vertical stems.
        stroke_round_polyline(
            pixmap,
            &[
                (99.0 * s + dx, 166.0 * s + dy),
                (99.0 * s + dx, 84.0 * s + dy),
            ],
            13.0 * s,
            color,
            false,
        );
        stroke_round_polyline(
            pixmap,
            &[
                (173.0 * s + dx, 150.0 * s + dy),
                (173.0 * s + dx, 68.0 * s + dy),
            ],
            13.0 * s,
            color,
            false,
        );

        // Angled top beam.
        let beam = [
            (93.0 * s + dx, 82.0 * s + dy),
            (179.0 * s + dx, 64.0 * s + dy),
            (179.0 * s + dx, 88.0 * s + dy),
            (93.0 * s + dx, 106.0 * s + dy),
        ];
        painter::filled_polygon(pixmap, &beam, color);
    }
}

fn fill_tilted_ellipse(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    angle_rad: f32,
    color: Color,
) {
    let rect = match tiny_skia::Rect::from_xywh(-rx, -ry, rx * 2.0, ry * 2.0) {
        Some(rect) => rect,
        None => return,
    };
    let mut builder = PathBuilder::new();
    builder.push_oval(rect);
    let Some(oval) = builder.finish() else {
        return;
    };
    let transform = Transform::from_rotate(angle_rad.to_degrees()).post_translate(cx, cy);
    let Some(path) = oval.transform(transform) else {
        return;
    };
    let paint = Paint {
        shader: Shader::SolidColor(color),
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

fn draw_photos(pixmap: &mut Pixmap, s: f32) {
    // Freeform layered Fluent pinwheel rosette without a heavy square card.
    let cx = 128.0 * s;
    let cy = 128.0 * s;

    shadow::shadow(
        pixmap,
        Rect::new(34.0 * s, 36.0 * s, 188.0 * s, 188.0 * s),
        94.0 * s,
        12.0 * s,
        4.0 * s,
        ThemeColor::rgba(15, 23, 42, 64),
    );

    let petals: [(f32, Color); 8] = [
        (0.0, Color::from_rgba8(244, 63, 94, 235)),
        (45.0, Color::from_rgba8(251, 146, 60, 235)),
        (90.0, Color::from_rgba8(250, 204, 21, 240)),
        (135.0, Color::from_rgba8(52, 211, 153, 235)),
        (180.0, Color::from_rgba8(34, 211, 238, 235)),
        (225.0, Color::from_rgba8(59, 130, 246, 235)),
        (270.0, Color::from_rgba8(139, 92, 246, 235)),
        (315.0, Color::from_rgba8(236, 72, 153, 235)),
    ];

    let base_petal = match painter::rounded_rect_path(
        Rect::new(-25.0 * s, -98.0 * s, 50.0 * s, 82.0 * s),
        25.0 * s,
    ) {
        Some(path) => path,
        None => return,
    };
    for &(angle, color) in &petals {
        let transform = Transform::from_rotate(angle).post_translate(cx, cy);
        if let Some(rotated) = base_petal.clone().transform(transform) {
            let paint = Paint {
                shader: Shader::SolidColor(color),
                anti_alias: true,
                ..Paint::default()
            };
            pixmap.fill_path(
                &rotated,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }
    painter::filled_circle(
        pixmap,
        (cx, cy),
        26.0 * s,
        Color::from_rgba8(255, 255, 255, 248),
    );
}

fn draw_settings(pixmap: &mut Pixmap, s: f32) {
    // Freeform Fluent brushed-titanium gear without a dark square box behind it.
    let cx = 128.0 * s;
    let cy = 128.0 * s;

    shadow::shadow(
        pixmap,
        Rect::new(cx - 86.0 * s, cy - 86.0 * s, 172.0 * s, 172.0 * s),
        86.0 * s,
        12.0 * s,
        5.0 * s,
        ThemeColor::rgba(0, 0, 0, 84),
    );

    if let Some(tooth) = painter::rounded_rect_path(
        Rect::new(-21.0 * s, -106.0 * s, 42.0 * s, 52.0 * s),
        11.0 * s,
    ) {
        let tooth_paint = Paint {
            shader: Shader::SolidColor(Color::from_rgba8(203, 213, 225, 255)),
            anti_alias: true,
            ..Paint::default()
        };
        for i in 0..8 {
            let angle = (i as f32) * 45.0;
            let transform = Transform::from_rotate(angle).post_translate(cx, cy);
            if let Some(rotated) = tooth.clone().transform(transform) {
                pixmap.fill_path(
                    &rotated,
                    &tooth_paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
    }

    let mut ring_builder = PathBuilder::new();
    ring_builder.push_circle(cx, cy, 82.0 * s);
    if let Some(path) = ring_builder.finish() {
        let shader = LinearGradient::new(
            Point::from_xy(cx - 82.0 * s, cy - 82.0 * s),
            Point::from_xy(cx + 82.0 * s, cy + 82.0 * s),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(248, 250, 252, 255)),
                GradientStop::new(1.0, Color::from_rgba8(148, 163, 184, 255)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap_or(Shader::SolidColor(Color::from_rgba8(226, 232, 240, 255)));
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    painter::filled_circle(
        pixmap,
        (cx, cy),
        46.0 * s,
        Color::from_rgba8(51, 65, 85, 255),
    );
    painter::filled_circle(
        pixmap,
        (cx, cy),
        30.0 * s,
        Color::from_rgba8(15, 23, 42, 255),
    );
    painter::stroke_circle(
        pixmap,
        (cx, cy),
        35.0 * s,
        4.5 * s,
        Color::from_rgba8(56, 189, 248, 235),
    );
}

/// Helper to build a single-segment rounded path if callers need icon geometry.
#[allow(dead_code)]
fn _unused_path_hint(_p: Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_showcase_icons_render_with_transparent_corners() {
        let mut signatures = Vec::new();
        for kind in ShowcaseIcon::ALL {
            let pixmap = render_showcase_icon(kind, 128).expect("icon");
            assert_eq!(pixmap.width(), 128);
            assert_eq!(pixmap.height(), 128);
            for (x, y) in [(0, 0), (127, 0), (0, 127), (127, 127)] {
                assert_eq!(
                    pixmap.pixel(x, y).map(|p| p.alpha()),
                    Some(0),
                    "corner ({x}, {y}) must be transparent for {kind:?}"
                );
            }
            let opaque_count = pixmap.pixels().iter().filter(|p| p.alpha() > 200).count();
            assert!(
                opaque_count > 3_500,
                "expected substantial opaque body for {kind:?}, got {opaque_count}"
            );
            let center = pixmap.pixel(64, 64).expect("center");
            let upper = pixmap.pixel(64, 34).expect("upper");
            signatures.push((center, upper, opaque_count));
        }
        for i in 0..signatures.len() {
            for j in (i + 1)..signatures.len() {
                assert_ne!(
                    signatures[i], signatures[j],
                    "icons {i} and {j} produced identical signatures"
                );
            }
        }
    }
}
