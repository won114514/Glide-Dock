//! Context menu measurement and software card rendering.

use std::sync::Arc;

use dock_core::state::{MenuEntry, MenuIcon};
use dock_core::theme::Palette;
use dock_core::{Point, Rect, Size};
use tiny_skia::{Color, Pixmap};

use crate::cache::{MenuBackdropCache, MenuBackdropKey, RenderCaches};
use crate::glyphs::MenuGlyph;
use crate::painter;
use crate::text_backend::{TextBackend, Weight};

/// A single row inside a context menu.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuRow {
    /// Row rectangle in menu-window coordinates.
    pub rect: Rect,
    /// Index into the entries slice.
    pub entry: usize,
    /// Whether this row can be hovered and clicked.
    pub clickable: bool,
}

/// Measured context menu layout (includes transparent room for the shadow).
#[derive(Debug, Clone, PartialEq)]
pub struct MenuLayout {
    /// Window size including the shadow margin.
    pub window: Size,
    /// Menu bubble rectangle in window coordinates.
    pub bubble: Rect,
    /// Clickable rows.
    pub rows: Vec<MenuRow>,
    /// Corner radius of the bubble.
    pub radius: f32,
    /// Shadow margin.
    pub margin: f32,
    /// Display scale used to measure the layout.
    pub scale: f32,
}

impl MenuLayout {
    /// Hit tests a point against clickable menu rows.
    #[must_use]
    pub fn hit(&self, point: Point) -> Option<usize> {
        self.rows
            .iter()
            .find(|row| row.clickable && row.rect.contains(point))
            .map(|row| row.entry)
    }

    /// Returns `true` when the point is inside the bubble (including small padding).
    #[must_use]
    pub fn inside_bubble(&self, point: Point) -> bool {
        self.bubble.inset(-4.0 * self.scale).contains(point)
    }
}

/// A menu render input.
pub struct MenuScene<'a> {
    /// Menu entries.
    pub entries: &'a [MenuEntry],
    /// Pre-measured layout.
    pub layout: &'a MenuLayout,
    /// Hovered entry index.
    pub hovered: Option<usize>,
    /// Pressed entry index.
    pub pressed: Option<usize>,
    /// Palette.
    pub palette: Palette,
}

/// A rendered menu frame plus its layout.
pub struct MenuFrame {
    /// Rendered pixels.
    pub pixmap: Pixmap,
    /// Layout used to draw them.
    pub layout: MenuLayout,
}

/// Measures a context menu.
#[must_use]
pub fn menu_layout(fonts: &dyn TextBackend, entries: &[MenuEntry], scale: f32) -> MenuLayout {
    menu_layout_with_measure(entries, scale, |label, size, weight| {
        fonts.measure(label, size, weight)
    })
}

pub(crate) fn menu_layout_cached(
    fonts: &dyn TextBackend,
    caches: &mut RenderCaches,
    entries: &[MenuEntry],
    scale: f32,
) -> MenuLayout {
    menu_layout_with_measure(entries, scale, |label, size, weight| {
        caches.layout.measure(fonts, label, size, weight)
    })
}

fn menu_layout_with_measure<F>(entries: &[MenuEntry], scale: f32, mut measure: F) -> MenuLayout
where
    F: FnMut(&str, f32, Weight) -> f32,
{
    let scale = scale.clamp(0.5, 4.0);
    let font_size = 13.0 * scale;
    let margin = 22.0 * scale;
    let bubble_pad_x = 5.0 * scale;
    let bubble_pad_y = 5.0 * scale;
    let row_pad_left = 11.0 * scale;
    let row_pad_right = 14.0 * scale;
    let icon_size = 15.0 * scale;
    let icon_gap = 9.0 * scale;
    let row_height = 30.0 * scale;
    let separator_height = 9.0 * scale;

    let mut text_width: f32 = 0.0;
    let mut content_height = 0.0;
    for entry in entries {
        match entry {
            MenuEntry::Action { label, chevron, .. } => {
                let reserve = if *chevron { 16.0 * scale } else { 0.0 };
                text_width = text_width.max(measure(label, font_size, Weight::Regular) + reserve);
                content_height += row_height;
            }
            MenuEntry::Separator => content_height += separator_height,
        }
    }
    // Bound the bubble so a pathological label cannot request a giant pixmap;
    // over-long text is ellipsized at draw time.
    let text_width = text_width.min(360.0 * scale);
    let bubble_width =
        (bubble_pad_x * 2.0 + row_pad_left + icon_size + icon_gap + text_width + row_pad_right)
            .max(168.0 * scale);
    let bubble_height = content_height + bubble_pad_y * 2.0;

    let bubble = Rect::new(margin, margin, bubble_width, bubble_height);
    let mut rows = Vec::with_capacity(entries.len());
    let mut y = bubble.top() + bubble_pad_y;
    for (index, entry) in entries.iter().enumerate() {
        let (height, clickable) = match entry {
            MenuEntry::Action { disabled, .. } => (row_height, !*disabled),
            MenuEntry::Separator => (separator_height, false),
        };
        let rect = Rect::new(
            bubble.left() + bubble_pad_x,
            y,
            bubble.width - bubble_pad_x * 2.0,
            height,
        );
        rows.push(MenuRow {
            rect,
            entry: index,
            clickable,
        });
        y += height;
    }

    MenuLayout {
        window: Size::new(bubble_width + margin * 2.0, bubble_height + margin * 2.0),
        bubble,
        rows,
        radius: 11.0 * scale,
        margin,
        scale,
    }
}

pub(crate) fn render_menu_scene(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    scene: &MenuScene<'_>,
) -> Option<MenuFrame> {
    let mut canvas = None;
    update_menu(text, caches, scene, &mut canvas)?;
    Some(MenuFrame {
        pixmap: canvas?.pixmap,
        layout: scene.layout.clone(),
    })
}

/// One open menu's mutable surface and immutable background.
pub struct MenuCanvas {
    pixmap: Pixmap,
    backdrop: Arc<Pixmap>,
    palette: Palette,
    hovered: Option<usize>,
    pressed: Option<usize>,
    dirty_all: bool,
    backdrop_ptr: usize,
}

impl MenuCanvas {
    /// Current fully composed menu, including shadow.
    pub fn pixmap(&self) -> &Pixmap {
        &self.pixmap
    }

    /// Marks the canvas stale so the next render overwrites it in place from
    /// the new backdrop when dimensions match, reusing the pixmap buffer.
    pub fn invalidate(&mut self) {
        self.dirty_all = true;
        self.backdrop_ptr = 0;
        self.hovered = None;
        self.pressed = None;
    }
}

pub(crate) fn update_menu<'a>(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    scene: &MenuScene<'_>,
    slot: &'a mut Option<MenuCanvas>,
) -> Option<&'a Pixmap> {
    let layout = scene.layout;
    let width = layout.window.width.ceil().max(1.0) as u32;
    let height = layout.window.height.ceil().max(1.0) as u32;
    let mut dirty = None;
    let reuse_same_scene = slot.as_ref().is_some_and(|canvas| {
        !canvas.dirty_all
            && canvas.palette == scene.palette
            && canvas.pixmap.width() == width
            && canvas.pixmap.height() == height
    });
    if reuse_same_scene {
        let canvas = slot.as_mut()?;
        if (canvas.hovered, canvas.pressed) != (scene.hovered, scene.pressed) {
            // At >= 1x, the half-DIP inset leaves disjoint rounded row bands.
            // At smaller scales antialiasing can cross the band boundary.
            if layout.scale >= 1.0 {
                dirty = Some([canvas.hovered, canvas.pressed, scene.hovered, scene.pressed]);
            } else {
                canvas
                    .pixmap
                    .data_mut()
                    .copy_from_slice(canvas.backdrop.data());
            }
            paint_rows(text, caches, scene, canvas, dirty);
        }
    } else {
        let backdrop = menu_backdrop(caches, scene)?;
        let backdrop_ptr = Arc::as_ptr(&backdrop) as usize;
        if let Some(canvas) = slot.as_mut()
            && canvas.pixmap.width() == backdrop.width()
            && canvas.pixmap.height() == backdrop.height()
        {
            if canvas.dirty_all
                || canvas.backdrop_ptr != backdrop_ptr
                || canvas.palette != scene.palette
            {
                canvas.pixmap.data_mut().copy_from_slice(backdrop.data());
                canvas.backdrop = backdrop;
                canvas.backdrop_ptr = backdrop_ptr;
                canvas.palette = scene.palette;
                canvas.dirty_all = false;
            }
            canvas.hovered = None;
            canvas.pressed = None;
            paint_rows(text, caches, scene, canvas, None);
        } else {
            let mut canvas = MenuCanvas {
                pixmap: backdrop.as_ref().clone(),
                backdrop,
                palette: scene.palette,
                hovered: None,
                pressed: None,
                dirty_all: false,
                backdrop_ptr,
            };
            paint_rows(text, caches, scene, &mut canvas, None);
            *slot = Some(canvas);
        }
    }
    Some(slot.as_ref()?.pixmap())
}

fn menu_backdrop(caches: &mut RenderCaches, scene: &MenuScene<'_>) -> Option<Arc<Pixmap>> {
    let layout = scene.layout;
    let width = layout.window.width.ceil().max(1.0) as u32;
    let height = layout.window.height.ceil().max(1.0) as u32;
    let scale = layout.scale.clamp(0.5, 4.0);
    let bubble = layout.bubble;
    let palette = scene.palette;

    // Only true separators draw a divider line; disabled action rows are also
    // non-clickable but must not be rendered as separators.
    let is_separator =
        |row: &MenuRow| matches!(scene.entries.get(row.entry), Some(MenuEntry::Separator));
    let separators: Vec<i32> = layout
        .rows
        .iter()
        .filter(|row| is_separator(row))
        .map(|row| row.rect.center().y.round() as i32)
        .collect();
    let backdrop_key = MenuBackdropKey {
        width,
        height,
        scale_bits: scale.to_bits(),
        palette,
        separators,
    };
    if let Some(cached) = caches
        .menu_backdrops
        .iter()
        .find(|cached| cached.key == backdrop_key)
    {
        Some(Arc::clone(&cached.pixmap))
    } else {
        let mut base = Pixmap::new(width, height)?;
        // Dual-pass soft shadow: wide ambient lift + tight contact shadow.
        painter::shadow(
            &mut base,
            bubble,
            layout.radius,
            18.0 * scale,
            7.0 * scale,
            palette.shadow.scale_alpha(0.85),
        );
        painter::shadow(
            &mut base,
            bubble,
            layout.radius,
            5.0 * scale,
            1.5 * scale,
            palette.shadow.scale_alpha(0.45),
        );
        // Frosted vertical gradient body.
        painter::fill_rounded_vertical(
            &mut base,
            bubble,
            layout.radius,
            painter::color(palette.menu_bg),
            painter::color(palette.menu_bg_bottom),
        );
        // Subtle glass sheen across the upper portion of the card.
        let sheen_rect = Rect::new(bubble.x, bubble.y, bubble.width, bubble.height * 0.45);
        painter::fill_rounded_vertical(
            &mut base,
            sheen_rect,
            layout.radius,
            Color::from_rgba8(255, 255, 255, 14),
            Color::from_rgba8(255, 255, 255, 0),
        );
        // Crisp inner top highlight + outer 1px hairline border.
        painter::stroke_rounded(
            &mut base,
            bubble.inset(1.25),
            (layout.radius - 1.25).max(0.0),
            1.0,
            painter::color(palette.menu_highlight),
        );
        painter::stroke_rounded(
            &mut base,
            bubble.inset(0.5),
            (layout.radius - 0.5).max(0.0),
            1.0,
            painter::color(palette.menu_border),
        );
        for row in &layout.rows {
            if is_separator(row) {
                let y = row.rect.center().y;
                painter::line(
                    &mut base,
                    (row.rect.left() + 10.0 * scale, y),
                    (row.rect.right() - 10.0 * scale, y),
                    1.0,
                    painter::color(palette.separator),
                );
            }
        }
        if caches.menu_backdrops.len() >= 2 {
            caches.menu_backdrops.remove(0);
        }
        let base = Arc::new(base);
        caches.menu_backdrops.push(MenuBackdropCache {
            key: backdrop_key,
            pixmap: Arc::clone(&base),
        });
        Some(base)
    }
}

fn paint_rows(
    text: &dyn TextBackend,
    caches: &mut RenderCaches,
    scene: &MenuScene<'_>,
    canvas: &mut MenuCanvas,
    dirty: Option<[Option<usize>; 4]>,
) {
    let layout = scene.layout;
    let palette = scene.palette;
    let scale = layout.scale.clamp(0.5, 4.0);
    let pixmap = &mut canvas.pixmap;
    let font_size = 13.0 * scale;
    let row_radius = 6.5 * scale;
    for row in &layout.rows {
        if let Some(indices) = dirty {
            if !indices.contains(&Some(row.entry)) {
                continue;
            }
            let stride = pixmap.width() as usize * 4;
            let offset =
                |y: f32| (y.round() as usize).min(canvas.backdrop.height() as usize) * stride;
            let band = offset(row.rect.top())..offset(row.rect.bottom());
            pixmap.data_mut()[band.clone()].copy_from_slice(&canvas.backdrop.data()[band]);
        }
        let Some(entry) = scene.entries.get(row.entry) else {
            continue;
        };
        let MenuEntry::Action {
            label,
            icon,
            danger,
            chevron,
            checked,
            disabled,
            ..
        } = entry
        else {
            continue;
        };
        let hovered = !*disabled && scene.hovered == Some(row.entry);
        let pressed = !*disabled && scene.pressed == Some(row.entry);
        let pill_rect = row.rect.inset(0.5 * scale);
        if pressed {
            let fill = if *danger {
                palette.danger_hover_bg.scale_alpha(1.0)
            } else {
                palette.menu_pressed
            };
            painter::fill_rounded(pixmap, pill_rect, row_radius, painter::color(fill));
            painter::stroke_rounded(
                pixmap,
                pill_rect.inset(0.5),
                (row_radius - 0.5).max(0.0),
                1.0,
                painter::color(palette.menu_hover_border),
            );
        } else if hovered {
            let fill = if *danger {
                palette.danger_hover_bg
            } else {
                palette.menu_hover
            };
            let border = if *danger {
                palette.danger.with_alpha(48)
            } else {
                palette.menu_hover_border
            };
            painter::fill_rounded(pixmap, pill_rect, row_radius, painter::color(fill));
            painter::stroke_rounded(
                pixmap,
                pill_rect.inset(0.5),
                (row_radius - 0.5).max(0.0),
                1.0,
                painter::color(border),
            );
            // Fluent-style slim accent indicator along the left edge of the active row.
            let indicator_color = if *danger {
                palette.danger
            } else {
                palette.accent
            };
            let indicator_h = (pill_rect.height * 0.46).max(8.0 * scale);
            let indicator_w = (2.5 * scale).max(2.0);
            let indicator = Rect::new(
                pill_rect.left() + 2.0 * scale,
                pill_rect.center().y - indicator_h / 2.0,
                indicator_w,
                indicator_h,
            );
            painter::fill_rounded(
                pixmap,
                indicator,
                indicator_w / 2.0,
                painter::color(indicator_color),
            );
        }

        let text_color = if *disabled {
            palette.menu_text.scale_alpha(0.42)
        } else if *danger && (hovered || pressed) {
            palette.danger
        } else {
            palette.menu_text
        };
        let glyph_color = if *disabled {
            palette.menu_icon.scale_alpha(0.42)
        } else if *danger {
            if hovered || pressed {
                palette.danger
            } else {
                palette.danger.scale_alpha(0.84)
            }
        } else if *checked {
            palette.accent
        } else if hovered || pressed {
            palette.menu_text
        } else {
            palette.menu_icon
        };

        let icon_size = 15.0 * scale;
        let icon_box = Rect::new(
            row.rect.left() + 11.0 * scale,
            row.rect.center().y - icon_size / 2.0,
            icon_size,
            icon_size,
        );
        painter::menu_glyph(
            pixmap,
            if *checked {
                MenuGlyph::Check
            } else {
                glyph_for(*icon)
            },
            icon_box,
            painter::color(glyph_color),
        );
        let text_x = icon_box.right() + 9.0 * scale;
        let chevron_space = if *chevron { 16.0 * scale } else { 0.0 };
        let max_text = (row.rect.right() - 10.0 * scale - chevron_space - text_x).max(10.0);
        let (label, _) =
            caches
                .layout
                .get_or_measure(text, label, max_text, font_size, Weight::Regular);
        text.draw(
            pixmap,
            &label,
            text_x,
            text.centered_baseline(row.rect.center().y, font_size),
            font_size,
            text_color,
            Weight::Regular,
        );
        if *chevron {
            let x = row.rect.right() - 12.0 * scale;
            let y = row.rect.center().y;
            painter::line(
                pixmap,
                (x - 2.6 * scale, y - 3.6 * scale),
                (x + 1.0 * scale, y),
                1.3 * scale,
                painter::color(glyph_color),
            );
            painter::line(
                pixmap,
                (x + 1.0 * scale, y),
                (x - 2.6 * scale, y + 3.6 * scale),
                1.3 * scale,
                painter::color(glyph_color),
            );
        }
    }

    canvas.hovered = scene.hovered;
    canvas.pressed = scene.pressed;
}

fn glyph_for(icon: MenuIcon) -> MenuGlyph {
    match icon {
        MenuIcon::Open => MenuGlyph::Open,
        MenuIcon::Folder => MenuGlyph::Folder,
        MenuIcon::Trash => MenuGlyph::Trash,
        MenuIcon::Settings => MenuGlyph::Settings,
        MenuIcon::Power => MenuGlyph::Power,
        MenuIcon::Appearance => MenuGlyph::Appearance,
        MenuIcon::Backdrop => MenuGlyph::Backdrop,
        MenuIcon::Layers => MenuGlyph::Layers,
        MenuIcon::Check => MenuGlyph::Check,
        MenuIcon::Blank => MenuGlyph::Blank,
        MenuIcon::Start => MenuGlyph::Start,
        MenuIcon::Separator => MenuGlyph::Separator,
        MenuIcon::StoreApp => MenuGlyph::StoreApp,
        MenuIcon::Lock => MenuGlyph::Lock,
        MenuIcon::Shield => MenuGlyph::Shield,
        MenuIcon::NewWindow => MenuGlyph::NewWindow,
        MenuIcon::Image => MenuGlyph::Image,
        MenuIcon::Reset => MenuGlyph::Reset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::RenderCaches;
    use crate::text_backend::NoText;
    use dock_core::state::MenuAction;
    use dock_core::theme::Palette;

    fn center_pixel(entries: &[MenuEntry]) -> [u8; 4] {
        let layout = menu_layout(&NoText, entries, 1.0);
        let scene = MenuScene {
            entries,
            layout: &layout,
            hovered: None,
            pressed: None,
            palette: Palette::dark(),
        };
        let mut caches = RenderCaches::default();
        let frame = render_menu_scene(&NoText, &mut caches, &scene).expect("menu frame");
        let center = layout.rows[0].rect.center();
        let (cx, cy) = (center.x.round() as u32, center.y.round() as u32);
        let offset = (cy as usize * frame.pixmap.width() as usize + cx as usize) * 4;
        let data = frame.pixmap.data();
        [
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]
    }

    #[test]
    fn hover_and_press_updates_match_full_frames_at_fractional_dpi() {
        let entries = [
            MenuEntry::action("Open", MenuAction::Noop, MenuIcon::Open),
            MenuEntry::action("Lock", MenuAction::Noop, MenuIcon::Lock),
            MenuEntry::Separator,
            MenuEntry::disabled("Disabled", MenuIcon::Lock),
            MenuEntry::action("Last", MenuAction::Noop, MenuIcon::Open),
        ];
        for scale in [0.75, 1.0, 1.25, 1.5, 1.75, 2.0] {
            let layout = menu_layout(&NoText, &entries, scale);
            let mut caches = RenderCaches::default();
            let mut slot = None;
            let mut previous = None;
            for (hovered, pressed) in [
                (None, None),
                (Some(0), None),
                (Some(1), None),
                (Some(1), Some(1)),
                (Some(4), None),
                (Some(3), None),
                (None, None),
            ] {
                let scene = MenuScene {
                    entries: &entries,
                    layout: &layout,
                    hovered,
                    pressed,
                    palette: Palette::dark(),
                };
                let image = update_menu(&NoText, &mut caches, &scene, &mut slot).unwrap();
                let reference = render_menu_scene(&NoText, &mut caches, &scene).unwrap();
                assert!(
                    image.data() == reference.pixmap.data(),
                    "scale {scale}, hover {hovered:?}, press {pressed:?}"
                );
                let ptr = image.data().as_ptr();
                assert_eq!(*previous.get_or_insert(ptr), ptr);
            }
        }
    }

    #[test]
    fn invalidate_reuses_pixmap_buffer_and_matches_full_render() {
        let entries_a = [
            MenuEntry::action("Open", MenuAction::Noop, MenuIcon::Open),
            MenuEntry::Separator,
            MenuEntry::action("Remove", MenuAction::Noop, MenuIcon::Trash),
        ];
        let entries_b = [
            MenuEntry::action("Settings", MenuAction::Noop, MenuIcon::Settings),
            MenuEntry::action("Refresh", MenuAction::Noop, MenuIcon::Open),
            MenuEntry::action("Exit", MenuAction::Noop, MenuIcon::Power),
        ];
        let layout_a = menu_layout(&NoText, &entries_a, 1.0);
        let layout_b = menu_layout(&NoText, &entries_b, 1.0);
        let mut caches = RenderCaches::default();
        let mut slot = None;
        let scene_a = MenuScene {
            entries: &entries_a,
            layout: &layout_a,
            hovered: Some(0),
            pressed: None,
            palette: Palette::dark(),
        };
        let first_ptr = update_menu(&NoText, &mut caches, &scene_a, &mut slot)
            .unwrap()
            .data()
            .as_ptr();
        slot.as_mut().unwrap().invalidate();
        let scene_b = MenuScene {
            entries: &entries_b,
            layout: &layout_b,
            hovered: Some(2),
            pressed: None,
            palette: Palette::light(),
        };
        let second = update_menu(&NoText, &mut caches, &scene_b, &mut slot).unwrap();
        let reference = render_menu_scene(&NoText, &mut caches, &scene_b).unwrap();
        if second.width() == layout_a.window.width.ceil() as u32
            && second.height() == layout_a.window.height.ceil() as u32
        {
            assert_eq!(second.data().as_ptr(), first_ptr);
        }
        assert_eq!(second.data(), reference.pixmap.data());
    }

    #[test]
    fn disabled_action_is_not_rendered_as_a_separator() {
        // Same label/icon/geometry; only the disabled flag differs. A disabled row
        // must not paint a divider line through its center (the old bug keyed
        // separator drawing on `!clickable`, which disabled rows also satisfy).
        let disabled = [MenuEntry::disabled("已锁定", MenuIcon::Lock)];
        let enabled = [MenuEntry::action(
            "已锁定",
            MenuAction::Noop,
            MenuIcon::Lock,
        )];
        assert_eq!(
            center_pixel(&disabled),
            center_pixel(&enabled),
            "disabled row center must match a normal row, not a separator line"
        );
    }
}
