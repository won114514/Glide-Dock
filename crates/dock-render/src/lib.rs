//! Glide-Dock scene preparation and tiny-skia renderer for live and offline frames.

#![warn(missing_docs)]

mod cache;
mod frame;
pub mod glyphs;
pub mod icons;
mod menu;
pub mod painter;
pub mod preview;
mod scene;
pub mod shadow;
pub mod text;
pub mod text_backend;

use std::sync::Arc;

pub use frame::{DockFrame, DrawCommand, HitShape, MenuOverlay};
pub use menu::{MenuFrame, MenuLayout, MenuRow, MenuScene, menu_layout};
pub use scene::{DockScene, DragVisual, StartMenuStyle};
pub use text::Weight;
pub use text_backend::TextBackend;

use dock_core::Rect;
use dock_core::state::MenuEntry;
use dock_core::theme::Color as ThemeColor;
use tiny_skia::{Color, FilterQuality, Pixmap, PixmapPaint, Transform};

use crate::cache::{RenderCaches, ShadowCache, ShadowKey};
use crate::text::FontStack;

/// The Glide-Dock renderer. Owns the active text backend and render caches.
pub struct Renderer {
    text: Arc<dyn TextBackend>,
    caches: RenderCaches,
    start_style: StartMenuStyle,
    canvas: Option<Pixmap>,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    /// Creates a renderer with the built-in system font stack.
    #[must_use]
    pub fn new() -> Self {
        Self {
            text: Arc::new(FontStack::system()),
            caches: RenderCaches::default(),
            start_style: StartMenuStyle::Windows11,
            canvas: None,
        }
    }

    /// Creates a renderer backed by a custom [`TextBackend`] without loading
    /// font files into heap memory.
    #[must_use]
    pub fn with_text_backend(text: Arc<dyn TextBackend>) -> Self {
        Self {
            text,
            caches: RenderCaches::default(),
            start_style: StartMenuStyle::Windows11,
            canvas: None,
        }
    }

    /// Selects the Windows 10/11 Start artwork style.
    pub fn set_start_style(&mut self, style: StartMenuStyle) {
        self.start_style = style;
    }

    /// Creates a renderer with an explicit font stack.
    #[must_use]
    pub fn with_fonts(fonts: FontStack) -> Self {
        Self {
            text: Arc::new(fonts),
            caches: RenderCaches::default(),
            start_style: StartMenuStyle::Windows11,
            canvas: None,
        }
    }

    /// Releases cached shadow and glyph rasters when settling into idle.
    pub fn trim_caches(&mut self) {
        self.caches.trim();
        self.canvas = None;
    }

    /// Replaces the active text backend and clears cached glyph rasters.
    pub fn set_text_backend(&mut self, text: Arc<dyn TextBackend>) {
        self.text = text;
        self.caches.clear_text();
    }

    /// Access to the active text backend.
    #[must_use]
    pub fn fonts(&self) -> &dyn TextBackend {
        &*self.text
    }

    /// Renders the dock into a transparent window-sized pixmap.
    #[must_use]
    pub fn render_dock(&mut self, scene: &DockScene<'_>) -> Option<Pixmap> {
        let frame = self.prepare_frame(scene, None);
        self.render_frame(&frame)
    }

    /// Builds the ordered draw commands and the input geometry once per frame.
    #[must_use]
    pub fn prepare_frame(
        &mut self,
        scene: &DockScene<'_>,
        menu: Option<MenuOverlay<'_>>,
    ) -> DockFrame {
        scene::prepare_dock_frame(&*self.text, &mut self.caches, self.start_style, scene, menu)
    }

    /// Executes the prepared frame with tiny-skia into a fresh pixmap.
    #[must_use]
    pub fn render_frame(&mut self, frame: &DockFrame) -> Option<Pixmap> {
        let mut pixmap = Pixmap::new(frame.width, frame.height)?;
        self.render_frame_into(frame, &mut pixmap);
        Some(pixmap)
    }

    /// Executes the prepared frame with tiny-skia using a pooled pixmap buffer
    /// when dimensions are unchanged.
    #[must_use]
    pub fn render_frame_reusing(&mut self, frame: &DockFrame) -> Option<&Pixmap> {
        let reuse = self
            .canvas
            .as_ref()
            .is_some_and(|pixmap| pixmap.width() == frame.width && pixmap.height() == frame.height);
        if reuse {
            if let Some(pixmap) = self.canvas.as_mut() {
                pixmap.fill(Color::TRANSPARENT);
            }
        } else {
            self.canvas = Pixmap::new(frame.width, frame.height);
        }
        let mut pixmap = self.canvas.take()?;
        self.render_frame_into(frame, &mut pixmap);
        self.canvas = Some(pixmap);
        self.canvas.as_ref()
    }

    fn render_frame_into(&mut self, frame: &DockFrame, pixmap: &mut Pixmap) {
        if let Some((dock, radius)) = frame.native_glass_dock {
            // Keep the CPU layered surface interactive over native glass.
            painter::fill_rounded(pixmap, dock, radius, Color::from_rgba8(0, 0, 0, 1));
        }
        for command in &frame.commands {
            match *command {
                DrawCommand::Fill {
                    rect,
                    radius,
                    color,
                } => painter::fill_rounded(pixmap, rect, radius, painter::color(color)),
                DrawCommand::Vertical {
                    rect,
                    radius,
                    top,
                    bottom,
                } => painter::fill_rounded_vertical(
                    pixmap,
                    rect,
                    radius,
                    painter::color(top),
                    painter::color(bottom),
                ),
                DrawCommand::Stroke {
                    rect,
                    radius,
                    width,
                    color,
                } => painter::stroke_rounded(pixmap, rect, radius, width, painter::color(color)),
                DrawCommand::Line {
                    from,
                    to,
                    width,
                    color,
                } => painter::line(pixmap, from, to, width, painter::color(color)),
                DrawCommand::Circle {
                    center,
                    radius,
                    stroke: Some(width),
                    color,
                } => painter::stroke_circle(pixmap, center, radius, width, painter::color(color)),
                DrawCommand::Circle {
                    center,
                    radius,
                    stroke: None,
                    color,
                } => painter::filled_circle(pixmap, center, radius, painter::color(color)),
                DrawCommand::Polygon { points, len, color } => painter::filled_polygon(
                    pixmap,
                    &points[..usize::from(len).min(points.len())],
                    painter::color(color),
                ),
                DrawCommand::Glow {
                    rect,
                    spread,
                    color,
                    strength,
                } => painter::glow(pixmap, rect, spread, color, strength),
                DrawCommand::Shadow {
                    rect,
                    radius,
                    blur,
                    offset,
                    color,
                    dock,
                } => {
                    if dock {
                        self.draw_dock_shadow(pixmap, rect, radius, blur, offset, color);
                    } else {
                        painter::shadow(pixmap, rect, radius, blur, offset, color);
                    }
                }
                DrawCommand::Bitmap {
                    ref pixels,
                    transform,
                    opacity,
                } => {
                    let paint = PixmapPaint {
                        opacity,
                        quality: if transform.is_translate() {
                            FilterQuality::Nearest
                        } else {
                            FilterQuality::Bilinear
                        },
                        ..PixmapPaint::default()
                    };
                    pixmap.draw_pixmap(0, 0, pixels.as_ref().as_ref(), &paint, transform, None);
                }
            }
        }
    }

    fn draw_dock_shadow(
        &mut self,
        pixmap: &mut Pixmap,
        dock: Rect,
        radius: f32,
        blur: f32,
        offset: f32,
        color: ThemeColor,
    ) {
        let key = ShadowKey {
            width: pixmap.width(),
            height: pixmap.height(),
            x: (dock.x / 2.0).round() as i32,
            y: (dock.y / 2.0).round() as i32,
            rect_width: (dock.width / 2.0).round().max(1.0) as u32,
            rect_height: (dock.height / 2.0).round().max(1.0) as u32,
            radius: (radius / 2.0).round() as u32,
            blur: (blur / 2.0).round() as u32,
            offset: (offset / 2.0).round() as i32,
            color: u32::from_be_bytes([color.r, color.g, color.b, color.a]),
        };
        if self
            .caches
            .shadow
            .as_ref()
            .is_none_or(|cache| cache.key != key)
        {
            self.caches.shadow = shadow::shadow_layer_cropped(
                pixmap.width(),
                pixmap.height(),
                dock,
                radius,
                blur,
                offset,
                color,
            )
            .map(|shadow| ShadowCache { key, shadow });
        }
        if let Some(cache) = &self.caches.shadow {
            pixmap.draw_pixmap(
                cache.shadow.x,
                cache.shadow.y,
                cache.shadow.pixmap.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    }

    /// Measures the context menu for the given entries.
    #[must_use]
    pub fn menu_layout(&self, entries: &[MenuEntry], scale: f32) -> MenuLayout {
        menu_layout(&*self.text, entries, scale)
    }

    /// Renders a context menu using a previously measured layout.
    #[must_use]
    pub fn render_menu(&mut self, scene: &MenuScene<'_>) -> Option<MenuFrame> {
        menu::render_menu_scene(&*self.text, &mut self.caches, scene)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::models::DockConfig;
    use dock_core::state::{MenuEntry, MenuIcon};
    use dock_core::theme::Palette;
    use dock_core::{DockGeometry, DockItem, DockState, FrameLayout, Metrics};
    use icons::NoIcons;

    fn scene_config() -> DockConfig {
        let mut config = DockConfig::default();
        for index in 0..5 {
            config.items.push(DockItem::application(
                index + 1,
                format!("App {index}"),
                format!("C:\\Apps\\app{index}.exe"),
            ));
        }
        config
    }

    fn render_sample() -> Pixmap {
        let config = scene_config();
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let state = DockState::default();
        let mut renderer = Renderer::new();
        let scene = DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette: Palette::dark(),
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        };
        renderer.render_dock(&scene).expect("render")
    }

    #[test]
    fn start_widget_and_separator_draw_pixels() {
        let mut frame = DockFrame::new(64, 64);
        let rect = Rect::new(8.0, 8.0, 48.0, 48.0);
        let mut renderer = Renderer::new();
        scene::draw_start_widget(&mut frame, rect, 1.0, renderer.start_style);
        let pixmap = renderer.render_frame(&frame).expect("pixmap");
        assert!(pixmap.pixels().iter().any(|pixel| pixel.blue() > 150));

        let mut frame = DockFrame::new(64, 64);
        scene::draw_separator(
            &mut frame,
            rect,
            ThemeColor::rgba(255, 255, 255, 180),
            1.0,
            1.0,
        );
        let separator = renderer.render_frame(&frame).expect("pixmap");
        assert!(separator.pixels().iter().any(|pixel| pixel.alpha() > 0));

        let mut frame = DockFrame::new(64, 64);
        renderer.set_start_style(StartMenuStyle::Windows10);
        scene::draw_start_widget(&mut frame, rect, 1.0, renderer.start_style);
        let win10 = renderer.render_frame(&frame).expect("pixmap");
        assert!(
            win10
                .pixels()
                .iter()
                .any(|pixel| pixel.green() > 140 && pixel.blue() > 200)
        );
    }

    #[test]
    fn renders_opaque_dock_pixels() {
        let pixmap = render_sample();
        assert!(pixmap.width() > 100);
        assert!(pixmap.pixels().iter().any(|pixel| pixel.alpha() > 240));
        assert!(pixmap.pixels().iter().any(|pixel| pixel.alpha() == 0));
    }

    #[test]
    fn empty_state_renders_hint() {
        let config = DockConfig::default();
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(0, &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[]);
        let state = DockState::default();
        let mut renderer = Renderer::new();
        let scene = DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette: Palette::dark(),
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        };
        let pixmap = renderer.render_dock(&scene).expect("render");
        assert!(pixmap.pixels().iter().any(|pixel| pixel.alpha() > 200));
    }

    #[test]
    fn menu_layout_measures_rows() {
        let renderer = Renderer::new();
        let entries = vec![
            MenuEntry::action("Open", dock_core::MenuAction::Activate(1), MenuIcon::Open),
            MenuEntry::Separator,
            MenuEntry::danger("Remove", dock_core::MenuAction::Remove(1), MenuIcon::Trash),
        ];
        let layout = renderer.menu_layout(&entries, 1.0);
        assert_eq!(layout.rows.len(), 3);
        assert!(layout.window.width > layout.bubble.width);
        assert!(layout.rows[1].rect.height < layout.rows[0].rect.height);
        let hit = layout.hit(layout.rows[0].rect.center());
        assert_eq!(hit, Some(0));
        assert!(layout.inside_bubble(layout.bubble.center()));
    }

    #[test]
    fn menu_renders_with_hover() {
        let mut renderer = Renderer::new();
        let entries = vec![
            MenuEntry::action("Open", dock_core::MenuAction::Activate(1), MenuIcon::Open),
            MenuEntry::action(
                "Show in Explorer",
                dock_core::MenuAction::OpenLocation(1),
                MenuIcon::Folder,
            ),
        ];
        let layout = renderer.menu_layout(&entries, 1.0);
        let scene = MenuScene {
            entries: &entries,
            layout: &layout,
            hovered: Some(1),
            pressed: None,
            palette: Palette::dark(),
        };
        let frame = renderer.render_menu(&scene).expect("menu");
        assert_eq!(frame.pixmap.width(), layout.window.width.ceil() as u32);
        assert!(
            frame
                .pixmap
                .pixels()
                .iter()
                .any(|pixel| pixel.alpha() > 200)
        );
    }

    #[test]
    fn appearance_and_behavior_do_not_break_render() {
        let mut config = scene_config();
        config.appearance.opacity = 0.95;
        config.behavior.show_tooltips = false;
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 2.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let state = DockState::default();
        let mut renderer = Renderer::new();
        let scene = DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette: Palette::light(),
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        };
        let pixmap = renderer.render_dock(&scene).expect("render");
        assert!(pixmap.width() > 500);
    }

    #[test]
    fn menu_layout_min_width() {
        let fonts = FontStack::empty();
        let layout = menu_layout(&fonts, &[], 1.0);
        assert!(layout.bubble.width >= 168.0);
        assert!(layout.rows.is_empty());
    }

    #[test]
    fn menu_separator_is_not_clickable_and_backdrop_caches() {
        let mut renderer = Renderer::new();
        let entries = vec![
            MenuEntry::action("打开", dock_core::MenuAction::Activate(1), MenuIcon::Open),
            MenuEntry::Separator,
            MenuEntry::action(
                "添加分隔线",
                dock_core::MenuAction::AddSeparator,
                MenuIcon::Separator,
            ),
            MenuEntry::action(
                "添加商店应用...",
                dock_core::MenuAction::AddStoreApp,
                MenuIcon::StoreApp,
            ),
        ];
        let layout = renderer.menu_layout(&entries, 1.0);
        assert_eq!(layout.hit(layout.rows[1].rect.center()), None);
        assert_eq!(layout.hit(layout.rows[2].rect.center()), Some(2));

        let _ = renderer.render_menu(&MenuScene {
            entries: &entries,
            layout: &layout,
            hovered: None,
            pressed: None,
            palette: Palette::dark(),
        });
        assert_eq!(renderer.caches.menu_backdrops.len(), 1);
        let _ = renderer.render_menu(&MenuScene {
            entries: &entries,
            layout: &layout,
            hovered: Some(2),
            pressed: Some(2),
            palette: Palette::dark(),
        });
        assert_eq!(renderer.caches.menu_backdrops.len(), 1);
        renderer.trim_caches();
        assert!(renderer.caches.menu_backdrops.is_empty());
    }

    #[test]
    fn reusing_frame_matches_fresh_frame() {
        let config = scene_config();
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let mut state = DockState::default();
        state.tooltip.index = Some(0);
        let mut renderer = Renderer::new();
        let scene = DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette: Palette::dark(),
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 1.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        };
        let frame = renderer.prepare_frame(&scene, None);
        let fresh = renderer.render_frame(&frame).expect("fresh");
        let reused = renderer.render_frame_reusing(&frame).expect("reused");
        assert_eq!(reused.pixels(), fresh.pixels());
    }
}
