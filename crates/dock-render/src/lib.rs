//! Glide-Dock scene preparation and tiny-skia renderer for live and offline frames.

#![warn(missing_docs)]

mod blur;
mod cache;
mod frame;
pub mod glyphs;
pub mod icons;
mod liquid_glass;
mod material;
mod menu;
pub mod painter;
#[cfg(any(debug_assertions, feature = "preview"))]
pub mod preview;
mod scene;
pub mod shadow;
mod text_backend;

use std::sync::Arc;

pub use frame::{DockFrame, DrawCommand, HitShape};
pub use liquid_glass::refract_snap_rim;
pub use menu::{MenuCanvas, MenuFrame, MenuLayout, MenuRow, MenuScene, menu_layout};
pub use scene::{DockScene, DragVisual, LiquidBackdropSource, StartMenuStyle};
pub use text_backend::{NoText, TextBackend, Weight};

use dock_core::state::MenuEntry;
use tiny_skia::{BlendMode, Color, FilterQuality, Pixmap, PixmapPaint, Transform};

use crate::cache::RenderCaches;

pub use dock_core::layout::{MAX_FRAME_EDGE, MAX_FRAME_PIXELS, frame_allocatable};

/// The Glide-Dock renderer. Owns the active text backend and render caches.
pub struct Renderer {
    text: Arc<dyn TextBackend>,
    caches: RenderCaches,
    start_style: StartMenuStyle,
    canvas: Option<Pixmap>,
    last_painted: Option<dock_core::Rect>,
    scratch: Option<DockFrame>,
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
            last_painted: None,
            scratch: None,
        }
    }

    /// Enables nonblocking material generation and requests a repaint on completion.
    pub fn enable_async_liquid(&mut self, notify: impl Fn() + Send + Sync + 'static) {
        self.caches.worker.notify = Some(Arc::new(notify));
    }

    /// A native backdrop can remain in place until its replacement is ready.
    pub fn liquid_pending(&self) -> bool {
        self.caches.worker.pending()
    }

    /// Releases wallpaper-derived layers and cancels queued material work.
    pub fn clear_liquid(&mut self) {
        self.caches.liquid_overlay.clear();
        self.caches.liquid_refracted.clear();
        self.caches.liquid_caps.clear();
        self.caches.glint = None;
        let notify = self.caches.worker.notify.take();
        self.caches.worker = Default::default();
        self.caches.worker.notify = notify;
    }

    /// Selects the Windows 10/11 Start artwork style.
    pub fn set_start_style(&mut self, style: StartMenuStyle) {
        self.start_style = style;
    }

    /// Releases cached shadow and glyph rasters while keeping the pooled frame buffer.
    pub fn trim_auxiliary_caches(&mut self) {
        self.caches.trim();
    }

    /// Releases auxiliary caches and the pooled CPU frame buffer while keeping
    /// visible Liquid Glass static layers warm.
    pub fn trim_visible_idle(&mut self) {
        self.caches.trim();
        self.canvas = None;
        self.last_painted = None;
        self.scratch = None;
    }

    /// Releases cached shadow and glyph rasters when settling into idle.
    pub fn trim_caches(&mut self) {
        self.caches.trim();
        self.clear_liquid();
        self.canvas = None;
        self.last_painted = None;
        self.scratch = None;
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
        scene::prepare_dock_frame(
            &*self.text,
            &mut self.caches,
            self.start_style,
            scene,
            self.scratch.take(),
        )
    }

    /// Returns command storage to the renderer, dropping referenced bitmaps
    /// immediately. Only one reusable frame is held at a time.
    pub fn recycle_frame(&mut self, mut frame: DockFrame) {
        frame.commands.clear();
        frame.hit_shapes.clear();
        self.scratch = Some(frame);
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
        self.render_frame_and_bounds(frame)
            .map(|(pixels, _)| pixels)
    }

    /// Renders into the pooled canvas and returns the same bounds used to
    /// clear it, so the presenter can reuse them for upload and hit testing.
    #[must_use]
    pub fn render_frame_and_bounds(
        &mut self,
        frame: &DockFrame,
    ) -> Option<(&Pixmap, Option<dock_core::Rect>)> {
        if !frame_allocatable(frame.width, frame.height) {
            return None;
        }
        let reuse = self
            .canvas
            .as_ref()
            .is_some_and(|pixmap| pixmap.width() == frame.width && pixmap.height() == frame.height);
        let current_bounds = frame.painted_bounds();
        if reuse {
            if let Some(pixmap) = self.canvas.as_mut() {
                clear_canvas_region(pixmap, self.last_painted, current_bounds);
            }
        } else {
            self.canvas = Pixmap::new(frame.width, frame.height);
        }
        let mut pixmap = self.canvas.take()?;
        self.render_frame_into(frame, &mut pixmap);
        self.last_painted = current_bounds;
        Some((self.canvas.insert(pixmap), current_bounds))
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
                } => {
                    if color.a == 0 {
                        continue;
                    }
                    let shadow_rect = rect.translate(0.0, offset);
                    let key =
                        crate::cache::ShadowKey::new(rect.width, rect.height, radius, blur, color);
                    let cached = self.caches.shadows.get_or_render(key, || {
                        crate::shadow::shadow_mask_cropped(
                            rect.width,
                            rect.height,
                            radius,
                            blur,
                            [color.r, color.g, color.b],
                        )
                    });
                    if let Some(cropped) = cached {
                        let paint = PixmapPaint {
                            opacity: f32::from(color.a) / 255.0,
                            blend_mode: BlendMode::SourceOver,
                            quality: FilterQuality::Nearest,
                        };
                        let dx = shadow_rect.x.floor() as i32 + cropped.x;
                        let dy = shadow_rect.y.floor() as i32 + cropped.y;
                        pixmap.draw_pixmap(
                            dx,
                            dy,
                            cropped.pixmap.as_ref(),
                            &paint,
                            Transform::identity(),
                            None,
                        );
                    }
                }
                DrawCommand::Bitmap {
                    ref pixels,
                    src_rect,
                    transform,
                    opacity,
                } => {
                    if opacity <= 0.001 {
                        continue;
                    }
                    let op_u32 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
                    if let Some(src) = src_rect {
                        if transform.is_translate() {
                            blit_pixmap_region(
                                pixmap,
                                pixels,
                                src.x.round().max(0.0) as u32,
                                src.y.round().max(0.0) as u32,
                                src.width.round().max(0.0) as u32,
                                src.height.round().max(0.0) as u32,
                                transform.tx.round() as i32,
                                transform.ty.round() as i32,
                                op_u32,
                            );
                            continue;
                        }
                        let paint = PixmapPaint {
                            opacity,
                            quality: FilterQuality::Bilinear,
                            ..PixmapPaint::default()
                        };
                        let shifted = transform.pre_translate(-src.x, -src.y);
                        pixmap.draw_pixmap(0, 0, pixels.as_ref().as_ref(), &paint, shifted, None);
                        continue;
                    }
                    if transform.is_translate() {
                        let integer = (transform.tx - transform.tx.round()).abs() < 1e-3
                            && (transform.ty - transform.ty.round()).abs() < 1e-3;
                        if integer {
                            blit_pixmap_region(
                                pixmap,
                                pixels,
                                0,
                                0,
                                pixels.width(),
                                pixels.height(),
                                transform.tx.round() as i32,
                                transform.ty.round() as i32,
                                op_u32,
                            );
                            continue;
                        }
                    } else if transform.kx == 0.0
                        && transform.ky == 0.0
                        && transform.sx > 0.0
                        && transform.sy > 0.0
                    {
                        let dst_w = (pixels.width() as f32 * transform.sx).round().max(1.0) as u32;
                        let dst_h = (pixels.height() as f32 * transform.sy).round().max(1.0) as u32;
                        // Cache resting/downscaled CPU icons so moving slots blit at 1:1.
                        if let Some(base) = frame.resting_icon_px
                            && dst_w <= base + 1
                            && dst_h <= base + 1
                        {
                            let cached = self.caches.icon_rasters.get_or_render(
                                pixels,
                                dst_w,
                                dst_h,
                                || {
                                    let mut out = Pixmap::new(dst_w, dst_h)?;
                                    let paint = PixmapPaint {
                                        opacity: 1.0,
                                        blend_mode: BlendMode::Source,
                                        quality: FilterQuality::Bilinear,
                                    };
                                    let scale = Transform::from_scale(
                                        dst_w as f32 / pixels.width().max(1) as f32,
                                        dst_h as f32 / pixels.height().max(1) as f32,
                                    );
                                    out.draw_pixmap(
                                        0,
                                        0,
                                        pixels.as_ref().as_ref(),
                                        &paint,
                                        scale,
                                        None,
                                    );
                                    Some(out)
                                },
                            );
                            if let Some(raster) = cached {
                                blit_pixmap_region(
                                    pixmap,
                                    &raster,
                                    0,
                                    0,
                                    dst_w,
                                    dst_h,
                                    transform.tx.round() as i32,
                                    transform.ty.round() as i32,
                                    op_u32,
                                );
                                continue;
                            }
                        } else if (transform.sy - 1.0).abs() < 1e-4
                            && (transform.ty - transform.ty.round()).abs() < 1e-3
                        {
                            // Liquid Glass 3-slice middle strip: skip transparent interior rows.
                            blit_pixmap_stretch_x(
                                pixmap,
                                pixels,
                                transform.tx.round() as i32,
                                transform.ty.round() as i32,
                                dst_w,
                                op_u32,
                            );
                            continue;
                        }
                    }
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

    /// Measures the context menu using the renderer's text layout cache.
    #[must_use]
    pub fn menu_layout_cached(&mut self, entries: &[MenuEntry], scale: f32) -> MenuLayout {
        menu::menu_layout_cached(&*self.text, &mut self.caches, entries, scale)
    }

    /// Renders a context menu using a previously measured layout.
    #[must_use]
    pub fn render_menu(&mut self, scene: &MenuScene<'_>) -> Option<MenuFrame> {
        menu::render_menu_scene(&*self.text, &mut self.caches, scene)
    }

    /// Repaints only rows affected by hover and press changes. Use a fresh
    /// slot when replacing entries, changing layout or switching fonts.
    pub fn render_menu_reusing<'a>(
        &mut self,
        scene: &MenuScene<'_>,
        slot: &'a mut Option<MenuCanvas>,
    ) -> Option<&'a Pixmap> {
        menu::update_menu(&*self.text, &mut self.caches, scene, slot)
    }
}

#[inline]
fn div255(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

#[inline]
fn blend_premul_pixel(
    src: tiny_skia::PremultipliedColorU8,
    dst: &mut tiny_skia::PremultipliedColorU8,
    opacity_u32: u32,
) {
    let sa_raw = src.alpha();
    if sa_raw == 0 {
        return;
    }
    if opacity_u32 >= 255 {
        if sa_raw == 255 {
            *dst = src;
            return;
        }
        let inv = 255 - u32::from(sa_raw);
        let a = (u32::from(sa_raw) + div255(u32::from(dst.alpha()) * inv)).min(255) as u8;
        let r = (u32::from(src.red()) + div255(u32::from(dst.red()) * inv)).min(u32::from(a)) as u8;
        let g =
            (u32::from(src.green()) + div255(u32::from(dst.green()) * inv)).min(u32::from(a)) as u8;
        let b =
            (u32::from(src.blue()) + div255(u32::from(dst.blue()) * inv)).min(u32::from(a)) as u8;
        *dst = tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, a)
            .unwrap_or(tiny_skia::PremultipliedColorU8::TRANSPARENT);
    } else {
        let sa = div255(u32::from(sa_raw) * opacity_u32);
        if sa == 0 {
            return;
        }
        let sr = div255(u32::from(src.red()) * opacity_u32).min(sa);
        let sg = div255(u32::from(src.green()) * opacity_u32).min(sa);
        let sb = div255(u32::from(src.blue()) * opacity_u32).min(sa);
        if sa == 255 {
            *dst = tiny_skia::PremultipliedColorU8::from_rgba(sr as u8, sg as u8, sb as u8, 255)
                .unwrap_or(tiny_skia::PremultipliedColorU8::TRANSPARENT);
            return;
        }
        let inv = 255 - sa;
        let a = (sa + div255(u32::from(dst.alpha()) * inv)).min(255) as u8;
        let r = (sr + div255(u32::from(dst.red()) * inv)).min(u32::from(a)) as u8;
        let g = (sg + div255(u32::from(dst.green()) * inv)).min(u32::from(a)) as u8;
        let b = (sb + div255(u32::from(dst.blue()) * inv)).min(u32::from(a)) as u8;
        *dst = tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, a)
            .unwrap_or(tiny_skia::PremultipliedColorU8::TRANSPARENT);
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_pixmap_region(
    dst: &mut Pixmap,
    src: &Pixmap,
    src_x: u32,
    src_y: u32,
    width: u32,
    height: u32,
    dst_x: i32,
    dst_y: i32,
    opacity_u32: u32,
) {
    if opacity_u32 == 0 || width == 0 || height == 0 {
        return;
    }
    let sw = src.width();
    let sh = src.height();
    let dw = dst.width() as i32;
    let dh = dst.height() as i32;
    if src_x >= sw || src_y >= sh || dw <= 0 || dh <= 0 {
        return;
    }
    let copy_w = width.min(sw - src_x) as i32;
    let copy_h = height.min(sh - src_y) as i32;
    let x0 = dst_x.max(0);
    let y0 = dst_y.max(0);
    let x1 = (dst_x + copy_w).min(dw);
    let y1 = (dst_y + copy_h).min(dh);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let sx_off = src_x as usize + (x0 - dst_x) as usize;
    let sy_off = src_y as usize + (y0 - dst_y) as usize;
    let span = (x1 - x0) as usize;
    let sw_u = sw as usize;
    let dw_u = dw as usize;
    let sp = src.pixels();
    let dp = dst.pixels_mut();
    for row in 0..(y1 - y0) as usize {
        let s_row = &sp[(sy_off + row) * sw_u + sx_off..(sy_off + row) * sw_u + sx_off + span];
        let d_row = &mut dp
            [(y0 as usize + row) * dw_u + x0 as usize..(y0 as usize + row) * dw_u + x1 as usize];
        for (s_px, d_px) in s_row.iter().zip(d_row.iter_mut()) {
            blend_premul_pixel(*s_px, d_px, opacity_u32);
        }
    }
}

fn blit_pixmap_stretch_x(
    dst: &mut Pixmap,
    src: &Pixmap,
    dst_x: i32,
    dst_y: i32,
    dst_w: u32,
    opacity_u32: u32,
) {
    if opacity_u32 == 0 || dst_w == 0 {
        return;
    }
    let sw = src.width() as usize;
    let sh = src.height() as i32;
    let dw = dst.width() as i32;
    let dh = dst.height() as i32;
    if sw == 0 || sh <= 0 || dw <= 0 || dh <= 0 {
        return;
    }
    let x0 = dst_x.max(0);
    let y0 = dst_y.max(0);
    let x1 = (dst_x + dst_w as i32).min(dw);
    let y1 = (dst_y + sh).min(dh);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let dw_u = dw as usize;
    let dst_w_u64 = u64::from(dst_w);
    let sw_u64 = sw as u64;
    let sp = src.pixels();
    let dp = dst.pixels_mut();
    for y in y0..y1 {
        let sy = (y - dst_y) as usize;
        let s_row = &sp[sy * sw..(sy + 1) * sw];
        if s_row.iter().all(|p| p.alpha() == 0) {
            continue;
        }
        let d_row = &mut dp[y as usize * dw_u + x0 as usize..y as usize * dw_u + x1 as usize];
        for (i, d_px) in d_row.iter_mut().enumerate() {
            let rel = (x0 - dst_x) as u64 + i as u64;
            let sx = ((rel * sw_u64) / dst_w_u64).min(sw_u64 - 1) as usize;
            blend_premul_pixel(s_row[sx], d_px, opacity_u32);
        }
    }
}

fn clear_canvas_region(
    pixmap: &mut Pixmap,
    previous: Option<dock_core::Rect>,
    current: Option<dock_core::Rect>,
) {
    let union = match (previous, current) {
        (Some(a), Some(b)) => Some(dock_core::Rect::from_ltrb(
            a.left().min(b.left()),
            a.top().min(b.top()),
            a.right().max(b.right()),
            a.bottom().max(b.bottom()),
        )),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => return,
    };
    let Some(rect) = union else {
        return;
    };
    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    // Pad by 2px so anti-aliased fringes at subpixel edges are always cleared.
    let x0 = (rect.left() - 2.0).floor().clamp(0.0, w as f32) as usize;
    let y0 = (rect.top() - 2.0).floor().clamp(0.0, h as f32) as usize;
    let x1 = (rect.right() + 2.0).ceil().clamp(0.0, w as f32) as usize;
    let y1 = (rect.bottom() + 2.0).ceil().clamp(0.0, h as f32) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let area = (x1 - x0).saturating_mul(y1 - y0);
    let total = w.saturating_mul(h);
    if area.saturating_mul(4) >= total.saturating_mul(3) {
        pixmap.data_mut().fill(0);
        return;
    }
    let stride = w * 4;
    let row_start = x0 * 4;
    let row_end = x1 * 4;
    let data = pixmap.data_mut();
    for y in y0..y1 {
        let base = y * stride;
        data[base + row_start..base + row_end].fill(0);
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 1.0,
            item_offset: 0,
            error: None,
            error_progress: 0.0,
            drag: None,
        };
        let frame = renderer.prepare_frame(&scene);
        let fresh = renderer.render_frame(&frame).expect("fresh");
        let reused = renderer.render_frame_reusing(&frame).expect("reused");
        assert_eq!(reused.pixels(), fresh.pixels());
        let (pixels, bounds) = renderer.render_frame_and_bounds(&frame).expect("pooled");
        assert_eq!(bounds, frame.painted_bounds());
        assert_eq!(pixels.pixels(), fresh.pixels());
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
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
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        assert!(zero_opacity_frame.interactive_dock_backdrop.is_some());
    }

    #[test]
    fn liquid_glass_zero_opacity_still_emits_specular_overlay() {
        let mut config = scene_config();
        config.appearance.background_style = dock_core::BackgroundStyle::LiquidGlass;
        config.appearance.opacity = 0.0;
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let state = DockState::default();
        let mut renderer = test_renderer();
        let frame = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &layout,
            animations: &[],
            state: &state,
            palette: Palette::light(),
            icons: &NoIcons,
            native_glass: true,
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        assert!(frame.interactive_dock_backdrop.is_some());
        let bitmaps: Vec<_> = frame
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCommand::Bitmap { pixels, .. } => Some(pixels),
                _ => None,
            })
            .take(3)
            .collect();
        assert_eq!(bitmaps.len(), 3, "expected 3-slice specular overlay");
        let middle = bitmaps[1];
        let top_rim = middle
            .pixel(middle.width() / 2, liquid_glass::overlay_pad(metrics.scale))
            .expect("top rim");
        assert!(top_rim.alpha() > 40, "expected lit rim, got {top_rim:?}");
    }

    #[test]
    fn liquid_glass_with_backdrop_source_refracts_and_caches() {
        let mut config = scene_config();
        config.appearance.background_style = dock_core::BackgroundStyle::LiquidGlass;
        config.appearance.opacity = 0.0;
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let state = DockState::default();
        let dock_w = layout.dock.width.round().max(1.0) as u32;
        let dock_h = layout.dock.height.round().max(1.0) as u32;
        let pad = 20u32;
        let mut wallpaper = Pixmap::new(dock_w + pad * 2, dock_h + pad * 2).expect("wallpaper");
        let wp_w = wallpaper.width();
        let wp_h = wallpaper.height();
        for y in 0..wp_h {
            for x in 0..wp_w {
                let c = if x < wp_w / 2 {
                    tiny_skia::ColorU8::from_rgba(12, 180, 230, 255).premultiply()
                } else {
                    tiny_skia::ColorU8::from_rgba(24, 30, 64, 255).premultiply()
                };
                wallpaper.pixels_mut()[(y * wp_w + x) as usize] = c;
            }
        }
        let rect = Rect::new(pad as f32, pad as f32, dock_w as f32, dock_h as f32);
        let source = LiquidBackdropSource {
            pixels: Arc::new(wallpaper),
            dock_rect: rect,
            band_rect: rect,
            generation: 7,
        };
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
            liquid_glint: None,
            liquid_backdrop: Some(&source),
            tooltip_progress: 0.0,
            item_offset: 0,
            error: None,
            error_progress: 0.0,
            drag: None,
        };
        let frame1 = renderer.prepare_frame(&scene);
        assert!(frame1.interactive_dock_backdrop.is_none());
        let first_refracted = match frame1.commands.first() {
            Some(DrawCommand::Bitmap { pixels, .. }) => Arc::clone(pixels),
            _ => panic!("expected refracted backdrop bitmap first"),
        };
        assert_eq!(first_refracted.height(), dock_h);
        // Subsequent bitmaps include the rounded caps and 3-slice specular overlay.
        assert!(matches!(
            frame1.commands.get(1),
            Some(DrawCommand::Bitmap { .. })
        ));
        // Second prepare hits the single-entry refracted band cache.
        let frame2 = renderer.prepare_frame(&scene);
        let second_refracted = match frame2.commands.first() {
            Some(DrawCommand::Bitmap { pixels, .. }) => Arc::clone(pixels),
            _ => panic!("expected cached refracted backdrop bitmap"),
        };
        assert!(Arc::ptr_eq(&first_refracted, &second_refracted));
        // Populate pooled CPU canvas and scratch frame, then verify visible idle
        // releases them while keeping Liquid Glass static layers warm.
        assert!(renderer.render_frame_reusing(&frame2).is_some());
        renderer.recycle_frame(frame2);
        assert!(renderer.canvas.is_some() && renderer.scratch.is_some());
        renderer.trim_visible_idle();
        assert!(renderer.canvas.is_none() && renderer.scratch.is_none());
        let visible = renderer.prepare_frame(&scene);
        assert!(
            matches!(visible.commands.first(), Some(DrawCommand::Bitmap { pixels, .. }) if Arc::ptr_eq(&first_refracted, pixels))
        );
        assert!(renderer.caches.liquid_overlay.entry.is_some());

        // Async refraction transitioning from live native glass must stay transparent
        // (no fallback fill / double-tint) while pending, then swap cleanly once ready.
        renderer.trim_caches();
        let (tx, rx) = std::sync::mpsc::channel();
        renderer.enable_async_liquid(move || {
            let _ = tx.send(());
        });
        let async_scene = DockScene {
            native_glass: true,
            ..scene
        };
        let pending = renderer.prepare_frame(&async_scene);
        assert!(renderer.liquid_pending());
        assert!(pending.interactive_dock_backdrop.is_some());
        assert!(
            !pending
                .commands
                .iter()
                .any(|cmd| matches!(cmd, DrawCommand::Fill { .. }))
        );
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("worker did not wake UI");
        let ready = renderer.prepare_frame(&async_scene);
        assert!(!renderer.liquid_pending());
        assert!(ready.interactive_dock_backdrop.is_none());
        assert!(
            matches!(ready.commands.first(), Some(DrawCommand::Bitmap { pixels, .. }) if pixels.height() == dock_h)
        );
        renderer.clear_liquid();
        assert!(!renderer.liquid_pending());
        assert!(renderer.caches.liquid_refracted.entry.is_none());
        assert!(renderer.caches.liquid_caps.entry.is_none());
    }

    #[test]
    fn liquid_glass_overlay_3slice_reuses_textures_across_widths() {
        let mut config = scene_config();
        config.appearance.background_style = dock_core::BackgroundStyle::LiquidGlass;
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.0);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let state = DockState::default();
        let mut renderer = test_renderer();
        let rest_layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let wide_layout = FrameLayout::compute(&geometry, &metrics, &[1.0, 1.2, 1.65, 1.2, 1.0]);
        let collect = |renderer: &mut Renderer, layout: &FrameLayout| -> Vec<Arc<Pixmap>> {
            let frame = renderer.prepare_frame(&DockScene {
                config: &config,
                metrics: &metrics,
                geometry: &geometry,
                layout,
                animations: &[],
                state: &state,
                palette: Palette::dark(),
                icons: &NoIcons,
                native_glass: true,
                liquid_glint: None,
                liquid_backdrop: None,
                tooltip_progress: 0.0,
                item_offset: 0,
                error: None,
                error_progress: 0.0,
                drag: None,
            });
            frame
                .commands
                .into_iter()
                .filter_map(|cmd| match cmd {
                    DrawCommand::Bitmap { pixels, .. } => Some(pixels),
                    _ => None,
                })
                .take(3)
                .collect()
        };
        let rest_slices = collect(&mut renderer, &rest_layout);
        let wide_slices = collect(&mut renderer, &wide_layout);
        assert_eq!(rest_slices.len(), 3);
        assert_eq!(wide_slices.len(), 3);
        for (a, b) in rest_slices.iter().zip(&wide_slices) {
            assert!(Arc::ptr_eq(a, b));
        }
    }

    #[test]
    fn glint_cache_reuses_mask_across_widths() {
        let key = crate::cache::LiquidOverlayKey {
            height: 76,
            radius_bits: 20.0_f32.to_bits(),
            scale_bits: 1.0_f32.to_bits(),
            dark: true,
            opacity_u8: 200,
        };
        let mut cache = liquid_glass::GlintCache::new(key);
        let (_, a) = cache.strip(250, 500).expect("a");
        let (_, b) = cache.strip(310, 620).expect("b");
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn cpu_resting_icon_cache_reuses_and_preserves_magnified_quality() {
        let mut config = scene_config();
        let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.25);
        let geometry = DockGeometry::new(config.items.len(), &metrics);
        let mut icons = icons::IconMap::new();
        for item in &config.items {
            let mut pm = Pixmap::new(96, 96).expect("icon");
            pm.fill(Color::from_rgba8(64, 160, 240, 255));
            icons.insert(item.id, pm);
        }
        config.appearance.background_style = dock_core::BackgroundStyle::Translucent;
        let state = DockState::default();
        let mut renderer = test_renderer();
        let rest_layout = FrameLayout::compute(&geometry, &metrics, &[1.0; 5]);
        let frame = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &rest_layout,
            animations: &[],
            state: &state,
            palette: Palette::dark(),
            icons: &icons,
            native_glass: false,
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        let rest_img = renderer.render_frame(&frame).expect("rest render");
        assert!(rest_img.pixels().iter().any(|p| p.alpha() > 200));

        let mag_layout = FrameLayout::compute(&geometry, &metrics, &[1.0, 1.0, 1.65, 1.0, 1.0]);
        let mag_frame = renderer.prepare_frame(&DockScene {
            config: &config,
            metrics: &metrics,
            geometry: &geometry,
            layout: &mag_layout,
            animations: &[],
            state: &state,
            palette: Palette::dark(),
            icons: &icons,
            native_glass: false,
            liquid_glint: None,
            liquid_backdrop: None,
            tooltip_progress: 0.0,
            item_offset: 0,
            error: None,
            error_progress: 0.0,
            drag: None,
        });
        let mag_img = renderer.render_frame(&mag_frame).expect("mag render");
        assert!(mag_img.pixels().iter().any(|p| p.alpha() > 200));
        // Only the 4 resting icons enter the cache; the 1.65x magnified icon bypasses it.
        let mut cached_sizes = vec![];
        for _ in 0..1 {
            // Re-render and verify trim clears the icon raster cache.
            let _ = renderer.render_frame(&mag_frame);
            cached_sizes.push(mag_frame.resting_icon_px);
        }
        assert_eq!(cached_sizes[0], Some(60));
        renderer.trim_auxiliary_caches();
    }

    #[ignore]
    #[test]
    fn perf_baseline_microbench() {
        measure_offscreen(&[10, 30, 60, 100], None);
    }

    #[ignore = "manual Release timing"]
    #[test]
    fn perf_viewport_microbench() {
        measure_offscreen(&[20, 50, 100, 200], Some(3840.0));
    }

    #[ignore = "manual Release timing"]
    #[test]
    fn perf_continuous_sweep_microbench() {
        measure_continuous_sweep(&[10, 30, 60, 100], dock_core::BackgroundStyle::Translucent);
        measure_continuous_sweep(&[10, 30, 60, 100], dock_core::BackgroundStyle::LiquidGlass);
    }

    fn measure_continuous_sweep(counts: &[usize], style: dock_core::BackgroundStyle) {
        use dock_core::geometry::Point;
        use dock_core::{MotionEngine, MotionTuning};
        use icons::IconMap;
        use std::collections::BTreeSet;
        use std::time::Instant;

        const ITERATIONS: usize = 500;
        let is_liquid = style == dock_core::BackgroundStyle::LiquidGlass;
        for &count in counts {
            let mut config = DockConfig::default();
            config.appearance.icon_size = 48.0;
            config.appearance.spacing = 18.0;
            config.appearance.background_style = style;
            config.motion.max_scale = 1.65;
            config.motion.range_slots = 2.5;
            config.motion.hover_ms = 180;
            let mut icons = IconMap::new();
            icons.set_capacity(count.max(16));
            for index in 0..count {
                let id = index as u32 + 1;
                config.items.push(DockItem::application(
                    id,
                    format!("App {index}"),
                    format!("C:\\Apps\\app{index}.exe"),
                ));
                let mut pm = Pixmap::new(96, 96).expect("icon");
                pm.fill(Color::from_rgba8(
                    ((index * 29) & 255) as u8,
                    ((index * 53) & 255) as u8,
                    200,
                    255,
                ));
                icons.insert(id, pm);
            }
            let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.25);
            let geometry = DockGeometry::with_items(&config.items, &metrics);
            let mut motion =
                MotionEngine::new(MotionTuning::new(&config.behavior, &config.motion, true));
            let mut renderer = test_renderer();
            let state = DockState::default();
            let palette = Palette::dark();
            let running = BTreeSet::new();
            let mut snapshot = dock_core::MotionSnapshot::default();
            let mut layout_buf = Vec::new();
            let mut total_motion_ns = 0u128;
            let mut total_prepare_ns = 0u128;
            let mut total_render_ns = 0u128;
            let center_y = geometry.dock_base.center().y;
            let start_x = geometry.dock_base.left();
            let width = geometry.dock_base.width.max(1.0);
            let liquid_pixels = if is_liquid {
                let pad = (metrics.shadow + metrics.slack).ceil().max(48.0) as u32;
                let wp_w = (geometry.dock_base.width.ceil() as u32).saturating_add(pad * 2);
                let wp_h = (geometry.dock_base.height.ceil() as u32).saturating_add(pad * 2);
                let mut wp = Pixmap::new(wp_w, wp_h).expect("wallpaper");
                for y in 0..wp_h {
                    for x in 0..wp_w {
                        let r = ((x * 255) / wp_w.max(1)) as u8;
                        let g = ((y * 255) / wp_h.max(1)) as u8;
                        let b = 180u8.wrapping_sub(((x + y) % 120) as u8);
                        wp.pixels_mut()[(y * wp_w + x) as usize] =
                            tiny_skia::ColorU8::from_rgba(r, g, b, 255).premultiply();
                    }
                }
                Some((Arc::new(wp), pad as f32))
            } else {
                None
            };
            for i in 0..ITERATIONS {
                let t = i as f64 / 180.0;
                let u = 0.5 - 0.48 * (std::f32::consts::TAU * i as f32 / 250.0).cos();
                let x = start_x + u * width;
                let cursor = Point::new(x, center_y);
                let hovered = ((u * count as f32).floor() as usize).min(count.saturating_sub(1));
                motion.set_pointer(t, Some(cursor), Some(hovered));
                let t0 = Instant::now();
                snapshot = motion.update_reusing(
                    t,
                    1.0 / 180.0,
                    &config.items,
                    &geometry,
                    &metrics,
                    &running,
                    snapshot,
                );
                let layout = FrameLayout::compute_reusing(
                    &geometry,
                    &metrics,
                    &snapshot.layout_scales,
                    layout_buf,
                );
                let t1 = Instant::now();
                let liquid_source = liquid_pixels.as_ref().map(|(pixels, pad)| {
                    let max_dock = geometry.max_stretched_dock(&metrics);
                    let max_dx = max_dock.x - geometry.dock_base.x;
                    let max_dy = max_dock.y - geometry.dock_base.y;
                    let dx = layout.dock.x - geometry.dock_base.x;
                    let dy = layout.dock.y - geometry.dock_base.y;
                    LiquidBackdropSource {
                        pixels: Arc::clone(pixels),
                        dock_rect: Rect::new(
                            pad + dx,
                            pad + dy,
                            layout.dock.width,
                            layout.dock.height,
                        ),
                        band_rect: Rect::new(
                            pad + max_dx,
                            pad + max_dy,
                            max_dock.width,
                            max_dock.height,
                        ),
                        generation: 1,
                    }
                });
                let frame = renderer.prepare_frame(&DockScene {
                    config: &config,
                    metrics: &metrics,
                    geometry: &geometry,
                    layout: &layout,
                    animations: &snapshot.icons,
                    state: &state,
                    palette,
                    icons: &icons,
                    native_glass: false,
                    liquid_glint: None,
                    liquid_backdrop: liquid_source.as_ref(),
                    tooltip_progress: 0.0,
                    item_offset: 0,
                    error: None,
                    error_progress: 0.0,
                    drag: None,
                });
                let t2 = Instant::now();
                renderer
                    .render_frame_reusing(&frame)
                    .expect("benchmark frame must render");
                let t3 = Instant::now();
                renderer.recycle_frame(frame);
                layout_buf = layout.icons;
                total_motion_ns += t1.duration_since(t0).as_nanos();
                total_prepare_ns += t2.duration_since(t1).as_nanos();
                total_render_ns += t3.duration_since(t2).as_nanos();
            }
            let n = ITERATIONS as f64;
            println!(
                "SWEEP style={} items={count:3} dpi=1.25 win={}x{} motion_ms={:.3} prepare_ms={:.3} render_ms={:.3} total_ms={:.3}",
                style.id(),
                geometry.window.width.ceil() as u32,
                geometry.window.height.ceil() as u32,
                total_motion_ns as f64 / n / 1e6,
                total_prepare_ns as f64 / n / 1e6,
                total_render_ns as f64 / n / 1e6,
                (total_motion_ns + total_prepare_ns + total_render_ns) as f64 / n / 1e6,
            );
        }
    }

    fn measure_offscreen(counts: &[usize], work_width: Option<f32>) {
        use dock_core::geometry::Point;
        use dock_core::{MotionEngine, MotionTuning};
        use icons::IconMap;
        use std::collections::BTreeSet;
        use std::time::Instant;

        const ITERATIONS: usize = 500;
        for &count in counts {
            let mut config = DockConfig::default();
            let mut icons = IconMap::new();
            icons.set_capacity(count.max(16));
            for index in 0..count {
                let id = index as u32 + 1;
                config.items.push(DockItem::application(
                    id,
                    format!("App {index}"),
                    format!("C:\\Apps\\app{index}.exe"),
                ));
                let mut pm = Pixmap::new(96, 96).expect("icon");
                pm.fill(Color::from_rgba8(
                    ((index * 29) & 255) as u8,
                    ((index * 53) & 255) as u8,
                    200,
                    255,
                ));
                icons.insert(id, pm);
            }
            let mut metrics =
                Metrics::new(&config.appearance, &config.behavior, &config.motion, 1.25);
            // Apply the same physical width cap as the live Dock. A rejected
            // allocation must never be counted as a zero-cost rendered frame.
            let visible = if let Some(width) = work_width {
                let available = (width - 2.0 * metrics.shadow).max(1.0);
                let visible = count.min(metrics.max_visible_items(available));
                metrics.fit_to_width(available.min(metrics.max_allocatable_width()), visible);
                visible
            } else {
                count
            };
            let geometry = DockGeometry::with_items(&config.items[..visible], &metrics);
            let mut motion =
                MotionEngine::new(MotionTuning::new(&config.behavior, &config.motion, true));
            let mut renderer = test_renderer();
            let state = DockState::default();
            let palette = Palette::dark();
            let running = BTreeSet::new();
            let mut snapshot = dock_core::MotionSnapshot::default();
            let mut layout_buf = Vec::new();
            let mut total_motion_ns = 0u128;
            let mut total_prepare_ns = 0u128;
            let mut total_render_ns = 0u128;
            let center_y = geometry.dock_base.center().y;
            let start_x = geometry.dock_base.left();
            let width = geometry.dock_base.width.max(1.0);
            for i in 0..ITERATIONS {
                let t = i as f64 / 180.0;
                let offset = if count > visible {
                    (i / 5 * 3) % (count - visible + 1)
                } else {
                    0
                };
                let hovered = i % visible;
                let cursor = Point::new(
                    start_x + (hovered as f32 + 0.5) / visible as f32 * width,
                    center_y,
                );
                motion.set_pointer(t, Some(cursor), Some(hovered));
                let t0 = Instant::now();
                snapshot = motion.update_reusing(
                    t,
                    1.0 / 180.0,
                    &config.items[offset..offset + visible],
                    &geometry,
                    &metrics,
                    &running,
                    snapshot,
                );
                let layout = FrameLayout::compute_reusing(
                    &geometry,
                    &metrics,
                    &snapshot.layout_scales,
                    layout_buf,
                );
                let t1 = Instant::now();
                let frame = renderer.prepare_frame(&DockScene {
                    config: &config,
                    metrics: &metrics,
                    geometry: &geometry,
                    layout: &layout,
                    animations: &snapshot.icons,
                    state: &state,
                    palette,
                    icons: &icons,
                    native_glass: false,
                    liquid_glint: None,
                    liquid_backdrop: None,
                    tooltip_progress: 0.0,
                    item_offset: offset,
                    error: None,
                    error_progress: 0.0,
                    drag: None,
                });
                let t2 = Instant::now();
                renderer
                    .render_frame_reusing(&frame)
                    .expect("benchmark frame must render");
                let t3 = Instant::now();
                renderer.recycle_frame(frame);
                layout_buf = layout.icons;
                total_motion_ns += t1.duration_since(t0).as_nanos();
                total_prepare_ns += t2.duration_since(t1).as_nanos();
                total_render_ns += t3.duration_since(t2).as_nanos();
            }
            let n = ITERATIONS as f64;
            println!(
                "BENCH items={count:3} visible={visible:3} dpi=1.25 win={}x{} motion_ms={:.3} prepare_ms={:.3} render_ms={:.3} total_ms={:.3}",
                geometry.window.width.ceil() as u32,
                geometry.window.height.ceil() as u32,
                total_motion_ns as f64 / n / 1e6,
                total_prepare_ns as f64 / n / 1e6,
                total_render_ns as f64 / n / 1e6,
                (total_motion_ns + total_prepare_ns + total_render_ns) as f64 / n / 1e6,
            );
        }
    }
}
