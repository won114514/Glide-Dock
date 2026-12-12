//! Glide-Dock scene preparation and tiny-skia renderer for live and offline frames.

#![warn(missing_docs)]

mod blur;
mod cache;
mod frame;
pub mod glass;
pub mod glyphs;
pub mod icons;
mod menu;
pub mod painter;
#[cfg(any(debug_assertions, feature = "preview"))]
pub mod preview;
mod scene;
pub mod shadow;
mod text_backend;

use std::sync::Arc;

pub use frame::{DockFrame, DrawCommand, GradientStop, HitShape};
pub use menu::{MenuFrame, MenuLayout, MenuRow, MenuScene, menu_layout};
pub use scene::{DockScene, DragVisual, RefractiveBackdrop, StartMenuStyle};
pub use text_backend::{NoText, TextBackend, Weight};

use dock_core::state::MenuEntry;
use tiny_skia::{BlendMode, Color, FilterQuality, Pixmap, PixmapPaint, Transform};

use crate::cache::RenderCaches;

/// Largest single frame edge accepted before refusing to allocate.
const MAX_FRAME_EDGE: u32 = 16_384;
/// Largest total frame pixel count (64 MiB of RGBA) accepted before refusing.
const MAX_FRAME_PIXELS: u64 = 16_777_216;

/// Guards against absurd frame dimensions aborting the process inside the
/// allocator: a pathological item count must degrade to "no frame", not crash.
fn frame_allocatable(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_FRAME_EDGE
        && height <= MAX_FRAME_EDGE
        && u64::from(width) * u64::from(height) <= MAX_FRAME_PIXELS
}

/// The Glide-Dock renderer. Owns the active text backend and render caches.
pub struct Renderer {
    text: Arc<dyn TextBackend>,
    caches: RenderCaches,
    start_style: StartMenuStyle,
    canvas: Option<Pixmap>,
    backdrop: Option<scene::RefractiveBackdrop>,
}

impl Renderer {
    /// Creates a renderer backed by a custom [`TextBackend`] without loading
    /// font files into heap memory.
    #[must_use]
    pub fn with_text_backend(text: Arc<dyn TextBackend>) -> Self {
        Self {
            text,
            caches: RenderCaches::default(),
            start_style: StartMenuStyle::Windows11,
            canvas: None,
            backdrop: None,
        }
    }

    /// Supplies the pixels captured behind the dock for refractive glass.
    ///
    /// Pass `None` to leave the material on the `HostBackdropBrush` path.
    pub fn set_backdrop(&mut self, backdrop: Option<scene::RefractiveBackdrop>) {
        self.backdrop = backdrop;
    }

    /// Selects the Windows 10/11 Start artwork style.
    pub fn set_start_style(&mut self, style: StartMenuStyle) {
        self.start_style = style;
    }

    /// Releases cached shadow and glyph rasters while keeping the pooled frame buffer.
    pub fn trim_auxiliary_caches(&mut self) {
        self.caches.trim();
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
    #[cfg(test)]
    #[must_use]
    pub fn render_dock(&mut self, scene: &DockScene<'_>) -> Option<Pixmap> {
        let frame = self.prepare_frame(scene);
        self.render_frame(&frame)
    }

    /// Builds the ordered draw commands and the input geometry once per frame.
    #[must_use]
    pub fn prepare_frame(&mut self, scene: &DockScene<'_>) -> DockFrame {
        // Placeholders for every entry are live during async icon load; size the
        // raster cache to the working set so it cannot evict itself mid-frame.
        self.caches
            .raster
            .set_capacity(scene.config.items.len().saturating_mul(2));
        scene::prepare_dock_frame(
            &*self.text,
            &mut self.caches,
            self.start_style,
            scene,
            self.backdrop.as_ref(),
        )
    }

    /// Executes the prepared frame with tiny-skia into a fresh pixmap.
    #[must_use]
    pub fn render_frame(&mut self, frame: &DockFrame) -> Option<Pixmap> {
        if !frame_allocatable(frame.width, frame.height) {
            return None;
        }
        let mut pixmap = Pixmap::new(frame.width, frame.height)?;
        self.render_frame_into(frame, &mut pixmap);
        Some(pixmap)
    }

    /// Executes the prepared frame with tiny-skia using a pooled pixmap buffer
    /// when dimensions are unchanged.
    #[must_use]
    pub fn render_frame_reusing(&mut self, frame: &DockFrame) -> Option<&Pixmap> {
        if !frame_allocatable(frame.width, frame.height) {
            return None;
        }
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
        if let Some((dock, radius)) = frame.interactive_dock_backdrop {
            // Keep the CPU layered surface interactive over native glass or transparent backgrounds.
            painter::fill_rounded(pixmap, dock, radius, Color::from_rgba8(0, 0, 0, 1));
        }
        for command in &frame.commands {
            match *command {
                DrawCommand::Fill {
                    rect,
                    radius,
                    color,
                } => painter::fill_rounded(pixmap, rect, radius, painter::color(color)),
                DrawCommand::FillVerticalGradient {
                    rect,
                    radius,
                    stops,
                } => painter::fill_rounded_vertical_gradient(pixmap, rect, radius, stops),
                DrawCommand::Stroke {
                    rect,
                    radius,
                    width,
                    color,
                } => painter::stroke_rounded(pixmap, rect, radius, width, painter::color(color)),
                DrawCommand::StrokeVerticalGradient {
                    rect,
                    radius,
                    width,
                    stops,
                } => painter::stroke_rounded_vertical_gradient(pixmap, rect, radius, width, stops),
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
                } => {
                    let key = crate::cache::ShadowKey::new(
                        pixmap.width(),
                        pixmap.height(),
                        rect,
                        radius,
                        blur,
                        offset,
                        color,
                    );
                    let cached = self.caches.shadows.get_or_render(key, || {
                        crate::shadow::shadow_layer_cropped(
                            pixmap.width(),
                            pixmap.height(),
                            rect,
                            radius,
                            blur,
                            offset,
                            color,
                        )
                    });
                    if let Some(cropped) = cached {
                        let paint = PixmapPaint {
                            opacity: 1.0,
                            blend_mode: BlendMode::SourceOver,
                            quality: FilterQuality::Nearest,
                        };
                        pixmap.draw_pixmap(
                            cropped.x,
                            cropped.y,
                            cropped.pixmap.as_ref(),
                            &paint,
                            Transform::identity(),
                            None,
                        );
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
        if let Some(clip_bottom) = frame.clip_bottom {
            let cutoff_y = clip_bottom.floor().max(0.0) as u32;
            if cutoff_y < pixmap.height() {
                let start = (cutoff_y as usize).saturating_mul(pixmap.width() as usize * 4);
                pixmap.data_mut()[start..].fill(0);
            }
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
    use dock_core::Rect;
    use dock_core::models::DockConfig;
    use dock_core::state::{MenuEntry, MenuIcon};
    use dock_core::theme::{Color as ThemeColor, Palette};
    use dock_core::{DockGeometry, DockItem, DockState, FrameLayout, Metrics};
    use icons::NoIcons;

    fn test_renderer() -> Renderer {
        Renderer::with_text_backend(Arc::new(NoText))
    }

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
        let mut renderer = test_renderer();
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
        let mut renderer = test_renderer();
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
        let mut renderer = test_renderer();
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
        let renderer = test_renderer();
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
        let mut renderer = test_renderer();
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
        let mut renderer = test_renderer();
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
        let fonts = NoText;
        let layout = menu_layout(&fonts, &[], 1.0);
        assert!(layout.bubble.width >= 168.0);
        assert!(layout.rows.is_empty());
    }

    #[test]
    fn menu_separator_is_not_clickable_and_backdrop_caches() {
        let mut renderer = test_renderer();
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
    fn disabled_menu_entry_is_not_clickable() {
        let mut renderer = test_renderer();
        let entries = vec![
            MenuEntry::action("打开", dock_core::MenuAction::Activate(1), MenuIcon::Open),
            MenuEntry::disabled("从 Dock 移除（已锁定）", MenuIcon::Lock),
        ];
        let layout = renderer.menu_layout(&entries, 1.0);
        assert_eq!(layout.hit(layout.rows[0].rect.center()), Some(0));
        assert_eq!(layout.hit(layout.rows[1].rect.center()), None);
        let frame = renderer
            .render_menu(&MenuScene {
                entries: &entries,
                layout: &layout,
                hovered: Some(1),
                pressed: None,
                palette: Palette::dark(),
            })
            .expect("menu");
        assert!(frame.pixmap.width() > 0);
    }

    #[test]
    fn clip_bottom_clears_lower_scanlines() {
        let mut frame = DockFrame::new(32, 32);
        frame.fill_rounded(
            Rect::new(0.0, 0.0, 32.0, 32.0),
            0.0,
            ThemeColor::rgb(255, 255, 255),
        );
        frame.clip_bottom = Some(10.0);
        let mut renderer = test_renderer();
        let pixmap = renderer.render_frame(&frame).expect("clipped");
        let row_bytes = 32 * 4;
        assert!(pixmap.data()[9 * row_bytes + 3] > 200);
        assert!(pixmap.data()[10 * row_bytes..].iter().all(|&b| b == 0));
    }

    #[test]
    fn reusing_frame_matches_fresh_frame() {
        let config = scene_config();
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let mut state = DockState::default();
        state.tooltip.index = Some(0);
        let mut renderer = test_renderer();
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
        let frame = renderer.prepare_frame(&scene);
        let fresh = renderer.render_frame(&frame).expect("fresh");
        let reused = renderer.render_frame_reusing(&frame).expect("reused");
        assert_eq!(reused.pixels(), fresh.pixels());
    }

    #[test]
    fn background_styles_emit_expected_borderless_commands_and_hit_zones() {
        let mut config = scene_config();
        let state = DockState::default();
        let mut renderer = test_renderer();
        let palette = Palette::dark();

        // Translucent: single borderless fill matching dock_glass tint.
        config.appearance.background_style = dock_core::BackgroundStyle::Translucent;
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let scene = DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette,
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        };
        let frame = renderer.prepare_frame(&scene);
        assert!(frame.interactive_dock_backdrop.is_none());
        assert!(
            !frame
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::Shadow { .. } | DrawCommand::Stroke { .. }))
        );
        match frame.commands.first() {
            Some(DrawCommand::Fill { color, .. }) => {
                assert_eq!(*color, palette.dock_glass(config.appearance.opacity));
            }
            _ => panic!("expected single borderless DrawCommand::Fill for translucent mode"),
        }

        // ClearGlass: lighter sheer fill, still borderless and shadowless.
        config.appearance.background_style = dock_core::BackgroundStyle::ClearGlass;
        let clear_frame = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette,
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        assert!(clear_frame.interactive_dock_backdrop.is_none());
        match clear_frame.commands.first() {
            Some(DrawCommand::Fill { color, .. }) => {
                assert_eq!(
                    *color,
                    palette.dock_background(
                        dock_core::BackgroundStyle::ClearGlass,
                        config.appearance.opacity
                    )
                );
            }
            _ => panic!("expected DrawCommand::Fill for clear glass mode"),
        }

        // Crystal fallback when native glass is unavailable degrades to ClearGlass tint.
        config.appearance.background_style = dock_core::BackgroundStyle::Crystal;
        let crystal_fallback = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette,
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        match crystal_fallback.commands.first() {
            Some(DrawCommand::Fill { color, .. }) => {
                assert_eq!(
                    *color,
                    palette.dock_background(
                        dock_core::BackgroundStyle::ClearGlass,
                        config.appearance.opacity
                    )
                );
            }
            _ => panic!("expected ClearGlass fallback fill when Crystal native glass unavailable"),
        }

        // Transparent: zero background fill commands, yet interactive hit zone is preserved.
        config.appearance.background_style = dock_core::BackgroundStyle::Transparent;
        let transparent_frame = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette,
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        assert!(transparent_frame.interactive_dock_backdrop.is_some());
        assert!(!transparent_frame.hit_shapes.is_empty());
        assert!(
            !transparent_frame
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::Fill { rect, .. } if *rect == layout.dock))
        );
        let transparent_pixmap = renderer
            .render_frame(&transparent_frame)
            .expect("render transparent");
        let center_pixel = transparent_pixmap
            .pixel(
                layout.dock.center().x.round() as u32,
                layout.dock.center().y.round() as u32,
            )
            .expect("center pixel");
        assert!(center_pixel.alpha() >= 1);

        // Zero opacity on ClearGlass also keeps the interactive hit zone.
        config.appearance.background_style = dock_core::BackgroundStyle::ClearGlass;
        config.appearance.opacity = 0.0;
        let zero_opacity_frame = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette,
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        assert!(zero_opacity_frame.interactive_dock_backdrop.is_some());

        // LiquidGlass: emits sculpted sheen + an angular specular rim bitmap on both
        // native and fallback paths.
        config.appearance.background_style = dock_core::BackgroundStyle::LiquidGlass;
        config.appearance.opacity = 0.78;
        let liquid_native = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette,
            icons: &NoIcons,
            native_glass: true,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        assert!(liquid_native.interactive_dock_backdrop.is_some());
        assert!(
            liquid_native
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::FillVerticalGradient { .. }))
        );
        assert!(
            liquid_native
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::Bitmap { .. }))
        );
        assert!(
            !liquid_native
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::Shadow { .. }))
        );

        let liquid_fallback = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette,
            icons: &NoIcons,
            native_glass: false,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        assert!(
            liquid_fallback
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::Fill { .. }))
        );
        assert!(
            liquid_fallback
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::Bitmap { .. }))
        );
        let liquid_pixmap = renderer
            .render_frame(&liquid_native)
            .expect("render liquid glass");
        let rim_top = liquid_pixmap
            .pixel(
                layout.dock.center().x.round() as u32,
                layout.dock.top().round() as u32,
            )
            .expect("rim top");
        assert!(rim_top.alpha() > 40);
        // The rim is lit by direction, not by height: at the same vertical position
        // the lit side must outshine the opposite side, which a vertical gradient
        // could never do.
        let mid_y = layout.dock.center().y.round() as u32;
        let left_rim = liquid_pixmap
            .pixel(layout.dock.left().round() as u32 + 1, mid_y)
            .expect("left rim");
        let right_rim = liquid_pixmap
            .pixel(layout.dock.right().round() as u32 - 2, mid_y)
            .expect("right rim");
        assert_ne!(
            left_rim.alpha(),
            right_rim.alpha(),
            "specular rim must vary with direction"
        );

        // Zero opacity on LiquidGlass suppresses specular overlays while keeping interactive hit zone.
        config.appearance.opacity = 0.0;
        let liquid_zero = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette,
            icons: &NoIcons,
            native_glass: true,
            tooltip_progress: 0.0,
            hover_progress: 0.0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        assert!(liquid_zero.interactive_dock_backdrop.is_some());
        assert!(!liquid_zero.commands.iter().any(|cmd| matches!(
            cmd,
            DrawCommand::FillVerticalGradient { .. } | DrawCommand::StrokeVerticalGradient { .. }
        )));
    }

    #[test]
    fn refractive_backdrop_paints_an_opaque_capsule_and_memoizes() {
        use tiny_skia::PremultipliedColorU8;

        let mut config = scene_config();
        config.appearance.background_style = dock_core::BackgroundStyle::LiquidGlass;
        config.appearance.opacity = 0.78;
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let state = DockState::default();
        let mut renderer = test_renderer();

        let pad = 12.0;
        let dock = layout.dock;
        let width = (dock.width + pad * 2.0).ceil() as u32;
        let height = (dock.height + pad * 2.0).ceil() as u32;
        let mut capture = Pixmap::new(width, height).expect("capture");
        for y in 0..height {
            for x in 0..width {
                let on = ((x / 3) + (y / 3)) % 2 == 0;
                let value = if on { 230 } else { 25 };
                capture.pixels_mut()[(y * width + x) as usize] =
                    PremultipliedColorU8::from_rgba(value, value, value, 255).expect("pixel");
            }
        }
        renderer.set_backdrop(Some(RefractiveBackdrop {
            pixels: Arc::new(capture),
            dock: Rect::new(pad, pad, dock.width, dock.height),
        }));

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
        let frame = renderer.prepare_frame(&scene);
        let bitmap_of = |frame: &DockFrame| {
            frame.commands.iter().find_map(|cmd| match cmd {
                DrawCommand::Bitmap { pixels, .. } => Some(Arc::clone(pixels)),
                _ => None,
            })
        };
        let first = bitmap_of(&frame).expect("refracted bitmap");
        let pixmap = renderer.render_frame(&frame).expect("render refractive");
        let center = pixmap
            .pixel(
                dock.center().x.round() as u32,
                dock.center().y.round() as u32,
            )
            .expect("capsule centre");
        assert_eq!(center.alpha(), 255, "the refracted slab must be opaque");

        // Nothing changed behind the dock, so the same bitmap is reused and the
        // Direct2D texture cache keeps its hit instead of re-uploading.
        let again = renderer.prepare_frame(&scene);
        let second = bitmap_of(&again).expect("refracted bitmap again");
        assert!(Arc::ptr_eq(&first, &second));

        // Without a capture the material falls back to the flat tint + overlay path.
        renderer.set_backdrop(None);
        let fallback = renderer.prepare_frame(&scene);
        assert!(
            fallback
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::Fill { .. }))
        );
    }
}
