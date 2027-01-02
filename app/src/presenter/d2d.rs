//! Direct2D execution of the shared frame commands.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use dock_core::{Color, Rect};
use dock_render::{DockFrame, DrawCommand};
use tiny_skia::{Pixmap, Transform};
use windows::Win32::Foundation::E_UNEXPECTED;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::core::{Error, Result};
use windows_numerics::{Matrix3x2, Vector2};

const UPLOAD_KEEP_CAP_BYTES: usize = 256 * 1024;
const MIN_TEXTURE_BUDGET_BYTES: usize = 8 * 1024 * 1024;
const MAX_TEXTURE_BUDGET_BYTES: usize = 24 * 1024 * 1024;
pub(super) const WARM_HIDDEN_TEXTURE_BUDGET_BYTES: usize = 4 * 1024 * 1024;
const MAX_SHADOW_CACHE_ENTRIES: usize = 8;
const MAX_SHADOW_CACHE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SINGLE_SHADOW_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ShadowKey {
    w_bits: u32,
    h_bits: u32,
    radius_bits: u32,
    blur_bits: u32,
    rgb: [u8; 3],
}

impl ShadowKey {
    fn new(width: f32, height: f32, radius: f32, blur: f32, fill: Color) -> Self {
        Self {
            w_bits: width.to_bits(),
            h_bits: height.to_bits(),
            radius_bits: radius.to_bits(),
            blur_bits: blur.to_bits(),
            rgb: [fill.r, fill.g, fill.b],
        }
    }
}

struct CachedShadow {
    bitmap: ID2D1Bitmap1,
    pad: f32,
    width: f32,
    height: f32,
    bytes: usize,
    last_used: u64,
}

pub(super) struct D2dPainter {
    device: ID2D1Device,
    context: ID2D1DeviceContext,
    shadow_context: Option<ID2D1DeviceContext>,
    shadow_effect_offscreen: Option<ID2D1Effect>,
    shadow_cache: HashMap<ShadowKey, CachedShadow>,
    shadow_cache_bytes: usize,
    target: Option<ID2D1Bitmap1>,
    factory: ID2D1Factory,
    solid: ID2D1SolidColorBrush,
    round_cap: ID2D1StrokeStyle,
    glow: Option<([u8; 3], ID2D1RadialGradientBrush)>,
    ramps: Vec<([Color; 5], ID2D1LinearGradientBrush)>,
    shadow: Option<ID2D1Effect>,
    shadow_source: Option<(D2D_SIZE_U, ID2D1Bitmap1)>,
    shadow_pending: bool,
    polygons: Vec<([i32; 8], u8, ID2D1PathGeometry)>,
    textures: HashMap<usize, Texture>,
    texture_bytes: usize,
    pub(super) texture_stats: super::TextureStats,
    texture_budget_bytes: usize,
    upload: Vec<u8>,
    icon_format: DXGI_FORMAT,
    draw_tick: u64,
    #[cfg(test)]
    shadow_flushes: usize,
    #[cfg(test)]
    shadow_cache_hits: usize,
    #[cfg(test)]
    shadow_cache_misses: usize,
}

struct Texture {
    source: Weak<Pixmap>,
    bitmap: ID2D1Bitmap1,
    bytes: usize,
    last_used: u64,
}

impl D2dPainter {
    pub(super) fn new(dxgi: &IDXGIDevice) -> Result<Self> {
        unsafe {
            let device = D2D1CreateDevice(dxgi, None)?;
            let context = device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            context.SetDpi(96.0, 96.0);
            let solid = context.CreateSolidColorBrush(&color(Color::TRANSPARENT), None)?;
            let factory = context.GetFactory()?;
            let round_cap = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    ..Default::default()
                },
                None,
            )?;
            let icon_format = if probe_rgba_bitmap_support(&context) {
                DXGI_FORMAT_R8G8B8A8_UNORM
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            };
            Ok(Self {
                device,
                context,
                shadow_context: None,
                shadow_effect_offscreen: None,
                shadow_cache: HashMap::new(),
                shadow_cache_bytes: 0,
                target: None,
                factory,
                solid,
                round_cap,
                glow: None,
                ramps: Vec::new(),
                shadow: None,
                shadow_source: None,
                shadow_pending: false,
                polygons: Vec::new(),
                textures: HashMap::new(),
                texture_bytes: 0,
                texture_stats: Default::default(),
                texture_budget_bytes: MIN_TEXTURE_BUDGET_BYTES,
                upload: Vec::new(),
                icon_format,
                draw_tick: 0,
                #[cfg(test)]
                shadow_flushes: 0,
                #[cfg(test)]
                shadow_cache_hits: 0,
                #[cfg(test)]
                shadow_cache_misses: 0,
            })
        }
    }

    pub(super) fn bind(&mut self, surface: &IDXGISurface) -> Result<()> {
        let properties =
            bitmap_properties(D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW);
        self.target = Some(unsafe {
            self.context
                .CreateBitmapFromDxgiSurface(surface, Some(&properties))
        }?);
        Ok(())
    }

    pub(super) fn unbind(&mut self) {
        unsafe { self.context.SetTarget(None::<&ID2D1Image>) };
        self.target = None;
    }

    #[cfg(test)]
    pub(super) fn draw(&mut self, frame: &DockFrame) -> Result<()> {
        self.draw_with_clear(frame, None, false)
    }

    pub(super) fn draw_with_clear(
        &mut self,
        frame: &DockFrame,
        clear_rect: Option<D2D_RECT_F>,
        skip_clear: bool,
    ) -> Result<()> {
        self.draw_tick = self.draw_tick.wrapping_add(1);
        if self.draw_tick.is_multiple_of(64) {
            self.prune_dead_textures();
        }
        let clipped = frame
            .clip_bottom
            .filter(|&bottom| bottom < frame.height as f32);
        let max_y = clipped.unwrap_or(frame.height as f32).max(0.0);
        let width_f = frame.width as f32;
        if skip_clear
            && frame
                .commands
                .iter()
                .all(|cmd| !command_visible(cmd, width_f, max_y))
        {
            return Ok(());
        }
        let mut frame_bitmap_bytes = 0usize;
        for command in &frame.commands {
            if let DrawCommand::Bitmap {
                pixels, opacity, ..
            } = command
                && *opacity > 0.001
            {
                frame_bitmap_bytes = frame_bitmap_bytes.saturating_add(pixmap_bytes(pixels));
            }
        }
        self.texture_budget_bytes = frame_bitmap_bytes
            .saturating_mul(2)
            .clamp(MIN_TEXTURE_BUDGET_BYTES, MAX_TEXTURE_BUDGET_BYTES);
        let target = self
            .target
            .as_ref()
            .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
        self.shadow_pending = false;
        unsafe {
            self.context.SetTarget(target);
            self.context.BeginDraw();
            self.context.SetTransform(&Matrix3x2::identity());
            if !skip_clear {
                if let Some(rect) = clear_rect {
                    self.context
                        .PushAxisAlignedClip(&rect, D2D1_ANTIALIAS_MODE_ALIASED);
                    self.context.Clear(None);
                    self.context.PopAxisAlignedClip();
                } else {
                    self.context.Clear(None);
                }
            }
            if let Some(bottom) = clipped {
                self.context.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: width_f,
                        bottom: bottom.max(0.0),
                    },
                    D2D1_ANTIALIAS_MODE_ALIASED,
                );
            }
        }
        let result = frame
            .commands
            .iter()
            .filter(|command| command_visible(command, width_f, max_y))
            .try_for_each(|command| self.draw_command(command));
        // End the batch and release the context binding even if an individual
        // command failed. The cached bitmap is released separately on resize.
        let end = unsafe {
            if clipped.is_some() {
                self.context.PopAxisAlignedClip();
            }
            self.context.EndDraw(None, None)
        };
        unsafe {
            self.context.SetTarget(None::<&ID2D1Image>);
            if let Some(shadow) = &self.shadow {
                shadow.SetInput(0, None::<&ID2D1Image>, true);
            }
        }
        if self.upload.capacity() > UPLOAD_KEEP_CAP_BYTES {
            self.upload = Vec::new();
        } else {
            self.upload.clear();
        }
        if self.texture_bytes > self.texture_budget_bytes {
            self.evict_textures_to_budget(self.texture_budget_bytes);
        }
        result.and(end)
    }

    pub(super) fn discard_textures(&mut self) {
        self.textures = HashMap::new();
        self.texture_bytes = 0;
        self.trim_deep();
    }

    /// Releases auxiliary GPU resources and trims live textures down to `warm_budget_bytes`
    /// (evicting least-recently-used entries) so brief hidden periods wake without burst uploads.
    pub(super) fn trim_hidden_warm(&mut self, warm_budget_bytes: usize) {
        self.trim_deep();
        self.evict_textures_lru_including_current(warm_budget_bytes);
    }

    /// Releases auxiliary GPU pipelines/effects on deep idle while keeping live
    /// icon textures intact when the dock stays visible.
    pub(super) fn trim_deep(&mut self) {
        self.trim();
        self.polygons = Vec::new();
        self.shadow_effect_offscreen = None;
        self.shadow_context = None;
        self.shadow_cache = HashMap::new();
        self.shadow_cache_bytes = 0;
        self.shadow = None;
        self.glow = None;
        self.ramps.clear();
    }

    /// Releases expired texture entries whose source `Arc<Pixmap>` has been dropped.
    pub(super) fn prune_dead_textures(&mut self) {
        let mut bytes = self.texture_bytes;
        self.textures.retain(|_, texture| {
            let alive = texture.source.strong_count() != 0;
            if !alive {
                bytes = bytes.saturating_sub(texture.bytes);
            }
            alive
        });
        self.texture_bytes = bytes;
    }

    fn evict_textures_to_budget(&mut self, budget: usize) {
        self.prune_dead_textures();
        while self.texture_bytes > budget {
            let oldest = self
                .textures
                .iter()
                .filter(|(_, texture)| texture.last_used < self.draw_tick)
                .min_by_key(|(_, texture)| texture.last_used)
                .map(|(&key, _)| key);
            let Some(key) = oldest else {
                break;
            };
            if let Some(removed) = self.textures.remove(&key) {
                self.texture_bytes = self.texture_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    fn evict_textures_lru_including_current(&mut self, budget: usize) {
        while self.texture_bytes > budget {
            let oldest = self
                .textures
                .iter()
                .min_by_key(|(_, texture)| texture.last_used)
                .map(|(&key, _)| key);
            let Some(key) = oldest else {
                break;
            };
            if let Some(removed) = self.textures.remove(&key) {
                self.texture_bytes = self.texture_bytes.saturating_sub(removed.bytes);
            }
        }
        self.textures.shrink_to_fit();
    }

    pub(super) fn trim(&mut self) {
        self.shadow_source = None;
        if self.upload.capacity() > UPLOAD_KEEP_CAP_BYTES {
            self.upload = Vec::new();
        } else {
            self.upload.clear();
        }
        self.prune_dead_textures();
        self.textures.shrink_to_fit();
        if let Some(shadow) = &self.shadow {
            unsafe {
                shadow.SetInput(0, None::<&ID2D1Image>, true);
            }
        }
    }

    fn draw_command(&mut self, command: &DrawCommand) -> Result<()> {
        unsafe {
            match *command {
                DrawCommand::Gradient {
                    rect,
                    radius,
                    width,
                    ramp,
                } => {
                    let [a, b] = ramp.axis(rect).map(point);
                    let idx = if let Some(i) =
                        self.ramps.iter().position(|(key, _)| *key == ramp.colors)
                    {
                        i
                    } else {
                        let stops = std::array::from_fn::<_, 5, _>(|i| {
                            gradient_stop(i as f32 * 0.25, ramp.colors[i])
                        });
                        let stops = gradient_stops(&self.context, &stops)?;
                        let brush = self.context.CreateLinearGradientBrush(
                            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                                startPoint: a,
                                endPoint: b,
                            },
                            None,
                            &stops,
                        )?;
                        if self.ramps.len() >= 12 {
                            self.ramps.remove(0);
                        }
                        self.ramps.push((ramp.colors, brush));
                        self.ramps.len() - 1
                    };
                    let brush = &self.ramps[idx].1;
                    brush.SetStartPoint(a);
                    brush.SetEndPoint(b);
                    let shape = round_rect(rect, radius);
                    if width > 0. {
                        self.context.DrawRoundedRectangle(
                            &shape,
                            brush,
                            width,
                            None::<&ID2D1StrokeStyle>,
                        );
                    } else {
                        self.context.FillRoundedRectangle(&shape, brush);
                    }
                }
                DrawCommand::Fill {
                    rect,
                    radius,
                    color: fill,
                } => {
                    self.solid.SetColor(&color(fill));
                    self.context
                        .FillRoundedRectangle(&round_rect(rect, radius), &self.solid);
                }
                DrawCommand::Stroke {
                    rect,
                    radius,
                    width,
                    color: stroke,
                } => {
                    self.solid.SetColor(&color(stroke));
                    self.context.DrawRoundedRectangle(
                        &round_rect(rect, radius),
                        &self.solid,
                        width,
                        None::<&ID2D1StrokeStyle>,
                    );
                }
                DrawCommand::Line {
                    from,
                    to,
                    width,
                    color: stroke,
                } => {
                    self.solid.SetColor(&color(stroke));
                    self.context.DrawLine(
                        point(from),
                        point(to),
                        &self.solid,
                        width,
                        &self.round_cap,
                    );
                }
                DrawCommand::Circle {
                    center,
                    radius,
                    stroke,
                    color: fill,
                } => {
                    self.solid.SetColor(&color(fill));
                    let ellipse = D2D1_ELLIPSE {
                        point: point(center),
                        radiusX: radius,
                        radiusY: radius,
                    };
                    if let Some(width) = stroke {
                        self.context.DrawEllipse(
                            &ellipse,
                            &self.solid,
                            width,
                            None::<&ID2D1StrokeStyle>,
                        );
                    } else {
                        self.context.FillEllipse(&ellipse, &self.solid);
                    }
                }
                DrawCommand::Polygon {
                    points,
                    len,
                    color: fill,
                } => {
                    self.polygon(&points[..usize::from(len).min(points.len())], fill)?;
                }
                DrawCommand::Glow {
                    rect,
                    spread,
                    color: fill,
                    strength,
                } => {
                    self.glow(rect, spread, fill, strength)?;
                }
                DrawCommand::Shadow {
                    rect,
                    radius,
                    blur,
                    offset,
                    color: fill,
                } => {
                    let translated = rect.translate(0.0, offset);
                    self.shadow(translated, radius, blur, fill)?;
                }
                DrawCommand::Bitmap {
                    ref pixels,
                    src_rect,
                    transform,
                    opacity,
                } => {
                    self.bitmap(pixels, src_rect, transform, opacity)?;
                }
            }
        }
        Ok(())
    }

    fn polygon(&mut self, points: &[(f32, f32)], fill: Color) -> Result<()> {
        if points.len() < 3 {
            return Ok(());
        }
        let (mut min_x, mut min_y) = points[0];
        let (mut max_x, mut max_y) = points[0];
        for &(x, y) in &points[1..] {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        let w = max_x - min_x;
        let h = max_y - min_y;
        if points.len() <= 4 && w > 0.001 && h > 0.001 {
            let mut key = [0i32; 8];
            for (index, &(x, y)) in points.iter().enumerate() {
                key[index * 2] = (((x - min_x) / w) * 100_000.0).round() as i32;
                key[index * 2 + 1] = (((y - min_y) / h) * 100_000.0).round() as i32;
            }
            let len = points.len() as u8;
            let index = if let Some(found) = self
                .polygons
                .iter()
                .position(|(k, cached_len, _)| *k == key && *cached_len == len)
            {
                found
            } else {
                let geometry = unsafe {
                    let geometry = self.factory.CreatePathGeometry()?;
                    let sink = geometry.Open()?;
                    sink.BeginFigure(
                        point((key[0] as f32 / 100_000.0, key[1] as f32 / 100_000.0)),
                        D2D1_FIGURE_BEGIN_FILLED,
                    );
                    for index in 1..points.len() {
                        sink.AddLine(point((
                            key[index * 2] as f32 / 100_000.0,
                            key[index * 2 + 1] as f32 / 100_000.0,
                        )));
                    }
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    sink.Close()?;
                    geometry
                };
                if self.polygons.len() >= 8 {
                    self.polygons.remove(0);
                }
                self.polygons.push((key, len, geometry));
                self.polygons.len() - 1
            };
            let geometry = &self.polygons[index].2;
            let matrix = Matrix3x2 {
                M11: w,
                M12: 0.0,
                M21: 0.0,
                M22: h,
                M31: min_x,
                M32: min_y,
            };
            unsafe {
                self.solid.SetColor(&color(fill));
                self.context.SetTransform(&matrix);
                self.context
                    .FillGeometry(geometry, &self.solid, None::<&ID2D1Brush>);
                self.context.SetTransform(&Matrix3x2::identity());
            }
            return Ok(());
        }

        let Some((&first, rest)) = points.split_first() else {
            return Ok(());
        };
        unsafe {
            let geometry = self.factory.CreatePathGeometry()?;
            let sink = geometry.Open()?;
            sink.BeginFigure(point(first), D2D1_FIGURE_BEGIN_FILLED);
            for &vertex in rest {
                sink.AddLine(point(vertex));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.solid.SetColor(&color(fill));
            self.context
                .FillGeometry(&geometry, &self.solid, None::<&ID2D1Brush>);
        }
        Ok(())
    }

    fn glow(&mut self, rect: Rect, spread: f32, fill: Color, strength: f32) -> Result<()> {
        let rgb = [fill.r, fill.g, fill.b];
        let needs_create = !matches!(&self.glow, Some((key, _)) if *key == rgb);
        if needs_create {
            // Equivalent to the CPU gradient with its transparent inner
            // radius at 30% and peak at 55% of the remaining interval.
            let transparent = fill.with_alpha(0);
            let stops = [
                gradient_stop(0.0, transparent),
                gradient_stop(0.30, transparent),
                gradient_stop(0.685, fill.with_alpha(255)),
                gradient_stop(1.0, transparent),
            ];
            let brush = unsafe {
                let stops = gradient_stops(&self.context, &stops)?;
                self.context.CreateRadialGradientBrush(
                    &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                        center: Vector2::new(0.0, 0.0),
                        gradientOriginOffset: Vector2::new(0.0, 0.0),
                        radiusX: 1.0,
                        radiusY: 1.0,
                    },
                    None,
                    &stops,
                )?
            };
            self.glow = Some((rgb, brush));
        }
        let Some((_, brush)) = &self.glow else {
            return Ok(());
        };
        let outer = (rect.width.max(rect.height) / 2.0 + spread).max(1.0);
        unsafe {
            brush.SetCenter(Vector2::new(rect.center().x, rect.center().y));
            brush.SetRadiusX(outer);
            brush.SetRadiusY(outer);
            brush.SetOpacity(0.55 * strength.clamp(0.0, 1.0) * (f32::from(fill.a) / 255.0));
            self.context
                .FillRectangle(&d2d_rect(rect.inset(-spread)), brush);
        }
        Ok(())
    }

    fn ensure_shadow_context(&mut self) -> Result<ID2D1DeviceContext> {
        if let Some(context) = &self.shadow_context {
            return Ok(context.clone());
        }
        let context = unsafe {
            let context = self
                .device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            context.SetDpi(96.0, 96.0);
            context
        };
        self.shadow_context = Some(context.clone());
        Ok(context)
    }

    fn ensure_shadow_effect(&mut self) -> Result<ID2D1Effect> {
        if let Some(effect) = &self.shadow {
            return Ok(effect.clone());
        }
        let effect = unsafe { self.context.CreateEffect(&CLSID_D2D1GaussianBlur)? };
        self.shadow = Some(effect.clone());
        Ok(effect)
    }

    fn ensure_shadow_source(&mut self, min_size: D2D_SIZE_U) -> Result<ID2D1Bitmap1> {
        let alloc_size = D2D_SIZE_U {
            width: min_size.width.next_multiple_of(64),
            height: min_size.height.next_multiple_of(64),
        };
        if let Some((cached, source)) = &self.shadow_source
            && cached.width >= min_size.width
            && cached.height >= min_size.height
        {
            return Ok(source.clone());
        }
        let offscreen = self.ensure_shadow_context()?;
        let properties = bitmap_properties(D2D1_BITMAP_OPTIONS_TARGET);
        let source = unsafe { offscreen.CreateBitmap(alloc_size, None, 0, &properties) }?;
        self.shadow_source = Some((alloc_size, source.clone()));
        Ok(source)
    }

    fn ensure_shadow_effect_offscreen(&mut self) -> Result<ID2D1Effect> {
        if let Some(effect) = &self.shadow_effect_offscreen {
            return Ok(effect.clone());
        }
        let offscreen = self.ensure_shadow_context()?;
        let effect = unsafe { offscreen.CreateEffect(&CLSID_D2D1GaussianBlur)? };
        self.shadow_effect_offscreen = Some(effect.clone());
        Ok(effect)
    }

    fn evict_shadow_cache_for(&mut self, needed_bytes: usize) {
        while !self.shadow_cache.is_empty()
            && (self.shadow_cache.len() >= MAX_SHADOW_CACHE_ENTRIES
                || self.shadow_cache_bytes.saturating_add(needed_bytes) > MAX_SHADOW_CACHE_BYTES)
        {
            let oldest = self
                .shadow_cache
                .iter()
                .filter(|(_, entry)| entry.last_used < self.draw_tick)
                .min_by_key(|(_, entry)| entry.last_used)
                .or_else(|| {
                    self.shadow_cache
                        .iter()
                        .min_by_key(|(_, entry)| entry.last_used)
                })
                .map(|(&key, _)| key);
            let Some(key) = oldest else {
                break;
            };
            if let Some(removed) = self.shadow_cache.remove(&key) {
                self.shadow_cache_bytes = self.shadow_cache_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    fn shadow(&mut self, rect: Rect, radius: f32, blur: f32, fill: Color) -> Result<()> {
        if fill.a == 0 || rect.width <= 0.0 || rect.height <= 0.0 {
            return Ok(());
        }
        let sigma = blur.max(1.0) / 2.0;
        let pad = (sigma * 3.0).ceil();
        let out_w = (rect.width.ceil() as u32)
            .saturating_add((pad as u32).saturating_mul(2))
            .saturating_add(2);
        let out_h = (rect.height.ceil() as u32)
            .saturating_add((pad as u32).saturating_mul(2))
            .saturating_add(2);
        let bytes = (out_w as usize)
            .saturating_mul(out_h as usize)
            .saturating_mul(4);
        if bytes > MAX_SINGLE_SHADOW_BYTES {
            return self.shadow_direct(rect, radius, blur, fill);
        }

        let key = ShadowKey::new(rect.width, rect.height, radius, blur, fill);
        if let Some(cached) = self.shadow_cache.get_mut(&key) {
            cached.last_used = self.draw_tick;
            #[cfg(test)]
            {
                self.shadow_cache_hits += 1;
            }
        } else {
            #[cfg(test)]
            {
                self.shadow_cache_misses += 1;
            }
            let src_size = D2D_SIZE_U {
                width: (rect.width.ceil() as u32).saturating_add(2),
                height: (rect.height.ceil() as u32).saturating_add(2),
            };
            let source = self.ensure_shadow_source(src_size)?;
            let offscreen = self.ensure_shadow_context()?;
            let effect = self.ensure_shadow_effect_offscreen()?;
            let properties = bitmap_properties(D2D1_BITMAP_OPTIONS_TARGET);
            let cached_bm = unsafe {
                offscreen.CreateBitmap(
                    D2D_SIZE_U {
                        width: out_w,
                        height: out_h,
                    },
                    None,
                    0,
                    &properties,
                )?
            };
            let local = Rect::new(1.0, 1.0, rect.width, rect.height);
            let opaque = Color::rgba(fill.r, fill.g, fill.b, 255);
            let brush = &self.solid;
            unsafe {
                offscreen.SetTarget(&source);
                offscreen.BeginDraw();
                offscreen.Clear(None);
                brush.SetColor(&color(opaque));
                offscreen.FillRoundedRectangle(&round_rect(local, radius), brush);
                let src_res = offscreen.EndDraw(None, None);
                offscreen.SetTarget(None::<&ID2D1Image>);
                src_res?;

                effect.SetInput(0, &source, true);
                effect.SetValue(
                    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                    D2D1_PROPERTY_TYPE_FLOAT,
                    &sigma.to_ne_bytes(),
                )?;
                let image_rect = D2D_RECT_F {
                    left: 1.0 - pad,
                    top: 1.0 - pad,
                    right: 1.0 - pad + out_w as f32,
                    bottom: 1.0 - pad + out_h as f32,
                };
                let output = effect.GetOutput()?;
                let origin = Vector2::new(0.0, 0.0);
                offscreen.SetTarget(&cached_bm);
                offscreen.BeginDraw();
                offscreen.Clear(None);
                offscreen.DrawImage(
                    &output,
                    Some(&origin),
                    Some(&image_rect),
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
                let dst_res = offscreen.EndDraw(None, None);
                offscreen.SetTarget(None::<&ID2D1Image>);
                effect.SetInput(0, None::<&ID2D1Image>, true);
                dst_res?;
            }
            self.evict_shadow_cache_for(bytes);
            if let Some(old) = self.shadow_cache.insert(
                key,
                CachedShadow {
                    bitmap: cached_bm,
                    pad,
                    width: out_w as f32,
                    height: out_h as f32,
                    bytes,
                    last_used: self.draw_tick,
                },
            ) {
                self.shadow_cache_bytes = self.shadow_cache_bytes.saturating_sub(old.bytes);
            }
            self.shadow_cache_bytes = self.shadow_cache_bytes.saturating_add(bytes);
        }

        let Some(cached) = self.shadow_cache.get(&key) else {
            return Ok(());
        };
        let dest = D2D_RECT_F {
            left: rect.x - cached.pad,
            top: rect.y - cached.pad,
            right: rect.x - cached.pad + cached.width,
            bottom: rect.y - cached.pad + cached.height,
        };
        let opacity = f32::from(fill.a) / 255.0;
        unsafe {
            self.context.DrawBitmap(
                &cached.bitmap,
                Some(&dest),
                opacity,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
        }
        Ok(())
    }

    fn shadow_direct(&mut self, rect: Rect, radius: f32, blur: f32, fill: Color) -> Result<()> {
        // Fallback for oversized shadows (> 2 MiB) that bypass the LRU shadow cache.
        if self.shadow_pending {
            // Finish the previous use before changing the reusable input.
            #[cfg(test)]
            {
                self.shadow_flushes += 1;
            }
            unsafe { self.context.Flush(None, None) }?;
        }
        let size = D2D_SIZE_U {
            width: rect.width.ceil() as u32 + 2,
            height: rect.height.ceil() as u32 + 2,
        };
        let source = self.ensure_shadow_source(size)?;
        let target = self.ensure_shadow_context()?;
        let shadow_effect = self.ensure_shadow_effect()?;
        let brush = &self.solid;
        let absolute = Vector2::new(rect.x.floor() - 1.0, rect.y.floor() - 1.0);
        let local = rect.translate(-absolute.X, -absolute.Y);
        let sigma = blur.max(1.0) / 2.0;
        unsafe {
            target.SetTarget(&source);
            target.BeginDraw();
            target.Clear(None);
            brush.SetColor(&color(fill));
            target.FillRoundedRectangle(&round_rect(local, radius), brush);
            let result = target.EndDraw(None, None);
            target.SetTarget(None::<&ID2D1Image>);
            result?;

            shadow_effect.SetInput(0, &source, true);
            shadow_effect.SetValue(
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                D2D1_PROPERTY_TYPE_FLOAT,
                &sigma.to_ne_bytes(),
            )?;
            let pad = (sigma * 3.0).ceil();
            let image_rect = D2D_RECT_F {
                left: local.left() - pad,
                top: local.top() - pad,
                right: local.right() + pad,
                bottom: local.bottom() + pad,
            };
            let output = shadow_effect.GetOutput()?;
            let origin = Vector2::new(absolute.X + image_rect.left, absolute.Y + image_rect.top);
            self.context.DrawImage(
                &output,
                Some(&origin),
                Some(&image_rect),
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
        }
        self.shadow_pending = true;
        Ok(())
    }

    fn bitmap(
        &mut self,
        pixels: &Arc<Pixmap>,
        src_rect: Option<Rect>,
        transform: Transform,
        opacity: f32,
    ) -> Result<()> {
        if opacity <= 0.001 {
            return Ok(());
        }
        let key = Arc::as_ptr(pixels) as usize;
        let hit = self.textures.get_mut(&key).is_some_and(|texture| {
            if let Some(source) = texture.source.upgrade()
                && Arc::ptr_eq(&source, pixels)
            {
                texture.last_used = self.draw_tick;
                true
            } else {
                false
            }
        });
        self.texture_stats.requests += 1;
        if hit {
            self.texture_stats.hits += 1;
        } else {
            let raw = pixels.data();
            let upload_ptr = if self.icon_format == DXGI_FORMAT_R8G8B8A8_UNORM {
                raw.as_ptr()
            } else {
                self.upload.resize(raw.len(), 0);
                let (src, _) = raw.as_chunks::<4>();
                let (dst, _) = self.upload.as_chunks_mut::<4>();
                for (source, target) in src.iter().zip(dst.iter_mut()) {
                    let px = u32::from_ne_bytes(*source);
                    let swapped = (px & 0xFF00_FF00)
                        | ((px & 0x00FF_0000) >> 16)
                        | ((px & 0x0000_00FF) << 16);
                    *target = swapped.to_ne_bytes();
                }
                self.upload.as_ptr()
            };
            let properties =
                bitmap_properties_with_format(self.icon_format, D2D1_BITMAP_OPTIONS_NONE);
            let bitmap = unsafe {
                self.context.CreateBitmap(
                    D2D_SIZE_U {
                        width: pixels.width(),
                        height: pixels.height(),
                    },
                    Some(upload_ptr.cast()),
                    pixels.width() * 4,
                    &properties,
                )?
            };
            self.texture_stats.upload_bytes += raw.len() as u64;
            let bytes = pixmap_bytes(pixels);
            if let Some(previous) = self.textures.remove(&key) {
                self.texture_bytes = self.texture_bytes.saturating_sub(previous.bytes);
            }
            self.textures.insert(
                key,
                Texture {
                    source: Arc::downgrade(pixels),
                    bitmap,
                    bytes,
                    last_used: self.draw_tick,
                },
            );
            self.texture_bytes = self.texture_bytes.saturating_add(bytes);
            if self.texture_bytes > self.texture_budget_bytes {
                self.evict_textures_to_budget(self.texture_budget_bytes);
            }
        }
        let Some(texture) = self.textures.get(&key) else {
            return Ok(());
        };
        let matrix = Matrix3x2 {
            M11: transform.sx,
            M12: transform.ky,
            M21: transform.kx,
            M22: transform.sy,
            M31: transform.tx,
            M32: transform.ty,
        };
        unsafe {
            self.context.SetTransform(&matrix);
            let interpolation = if transform.is_translate() {
                let integer = (transform.tx - transform.tx.round()).abs() < 1e-3
                    && (transform.ty - transform.ty.round()).abs() < 1e-3;
                if integer {
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
                } else {
                    D2D1_INTERPOLATION_MODE_LINEAR
                }
            } else {
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
            };
            if let Some(src) = src_rect {
                let dest = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: src.width,
                    bottom: src.height,
                };
                let source = D2D_RECT_F {
                    left: src.left(),
                    top: src.top(),
                    right: src.right(),
                    bottom: src.bottom(),
                };
                self.context.DrawBitmap(
                    &texture.bitmap,
                    Some(&dest),
                    opacity,
                    interpolation,
                    Some(&source),
                    None,
                );
            } else {
                self.context
                    .DrawBitmap(&texture.bitmap, None, opacity, interpolation, None, None);
            }
            self.context.SetTransform(&Matrix3x2::identity());
        }
        Ok(())
    }
}

pub(super) fn compute_partial_clear_rect(
    previous: Option<Rect>,
    current: Option<Rect>,
    width: u32,
    height: u32,
) -> (Option<D2D_RECT_F>, bool) {
    let union = match (previous, current) {
        (None, None) => return (None, true),
        (Some(a), Some(b)) => Rect::from_ltrb(
            a.left().min(b.left()),
            a.top().min(b.top()),
            a.right().max(b.right()),
            a.bottom().max(b.bottom()),
        ),
        (Some(a), None) | (None, Some(a)) => a,
    };
    let w = width as f32;
    let h = height as f32;
    let left = (union.left() - 2.0).floor().clamp(0.0, w);
    let top = (union.top() - 2.0).floor().clamp(0.0, h);
    let right = (union.right() + 2.0).ceil().clamp(0.0, w);
    let bottom = (union.bottom() + 2.0).ceil().clamp(0.0, h);
    if right <= left || bottom <= top {
        return (None, false);
    }
    let area = (right - left) * (bottom - top);
    let total = (w * h).max(1.0);
    if area > total * 0.85 {
        return (None, false);
    }
    (
        Some(D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        }),
        false,
    )
}

fn rect_intersects(rect: Rect, width: f32, max_y: f32) -> bool {
    rect.left() < width && rect.right() > 0.0 && rect.top() < max_y && rect.bottom() > 0.0
}

fn command_visible(command: &DrawCommand, width: f32, max_y: f32) -> bool {
    if width <= 0.0 || max_y <= 0.0 {
        return false;
    }
    match *command {
        DrawCommand::Gradient {
            rect,
            width: stroke,
            ..
        } => rect_intersects(rect.inset(-stroke * 0.5), width, max_y),
        DrawCommand::Fill { rect, color, .. } => {
            color.a > 0
                && rect.width > 0.0
                && rect.height > 0.0
                && rect_intersects(rect, width, max_y)
        }
        DrawCommand::Stroke {
            rect,
            width: sw,
            color,
            ..
        } => color.a > 0 && sw > 0.0 && rect_intersects(rect.inset(-sw), width, max_y),
        DrawCommand::Line {
            from,
            to,
            width: sw,
            color,
        } => {
            color.a > 0
                && sw > 0.0
                && rect_intersects(
                    Rect::from_ltrb(
                        from.0.min(to.0) - sw,
                        from.1.min(to.1) - sw,
                        from.0.max(to.0) + sw,
                        from.1.max(to.1) + sw,
                    ),
                    width,
                    max_y,
                )
        }
        DrawCommand::Circle {
            center,
            radius,
            stroke,
            color,
        } => {
            let r = radius + stroke.unwrap_or(0.0);
            color.a > 0
                && radius > 0.0
                && rect_intersects(
                    Rect::from_ltrb(center.0 - r, center.1 - r, center.0 + r, center.1 + r),
                    width,
                    max_y,
                )
        }
        DrawCommand::Polygon { points, len, color } => {
            let slice = &points[..usize::from(len).min(points.len())];
            if color.a == 0 || slice.len() < 3 {
                return false;
            }
            let (mut min_x, mut min_y) = slice[0];
            let (mut max_x, mut max_y_p) = slice[0];
            for &(x, y) in &slice[1..] {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y_p = max_y_p.max(y);
            }
            rect_intersects(Rect::from_ltrb(min_x, min_y, max_x, max_y_p), width, max_y)
        }
        DrawCommand::Glow {
            rect,
            spread,
            color,
            strength,
        } => color.a > 0 && strength > 0.001 && rect_intersects(rect.inset(-spread), width, max_y),
        DrawCommand::Shadow {
            rect,
            blur,
            offset,
            color,
            ..
        } => {
            let pad = (blur.max(1.0) / 2.0 * 3.0).ceil() + 1.0;
            color.a > 0
                && rect.width > 0.0
                && rect.height > 0.0
                && rect_intersects(rect.translate(0.0, offset).inset(-pad), width, max_y)
        }
        DrawCommand::Bitmap {
            ref pixels,
            src_rect,
            transform,
            opacity,
        } => {
            if opacity <= 0.001 {
                return false;
            }
            let (pw, ph) = match src_rect {
                Some(src) => (src.width, src.height),
                None => (pixels.width() as f32, pixels.height() as f32),
            };
            let corners = [(0.0f32, 0.0f32), (pw, 0.0), (0.0, ph), (pw, ph)];
            let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
            let (mut max_x, mut max_y_p) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
            for (cx, cy) in corners {
                let tx = transform.sx * cx + transform.kx * cy + transform.tx;
                let ty = transform.ky * cx + transform.sy * cy + transform.ty;
                min_x = min_x.min(tx);
                min_y = min_y.min(ty);
                max_x = max_x.max(tx);
                max_y_p = max_y_p.max(ty);
            }
            rect_intersects(Rect::from_ltrb(min_x, min_y, max_x, max_y_p), width, max_y)
        }
    }
}

fn pixmap_bytes(pixels: &Pixmap) -> usize {
    (pixels.width() as usize)
        .saturating_mul(pixels.height() as usize)
        .saturating_mul(4)
}

fn gradient_stops(
    context: &ID2D1DeviceContext,
    stops: &[D2D1_GRADIENT_STOP],
) -> Result<ID2D1GradientStopCollection1> {
    unsafe {
        context.CreateGradientStopCollection(
            stops,
            D2D1_COLOR_SPACE_SRGB,
            D2D1_COLOR_SPACE_SRGB,
            D2D1_BUFFER_PRECISION_8BPC_UNORM,
            D2D1_EXTEND_MODE_CLAMP,
            D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED,
        )
    }
}

fn gradient_stop(position: f32, fill: Color) -> D2D1_GRADIENT_STOP {
    D2D1_GRADIENT_STOP {
        position,
        color: color(fill),
    }
}

fn bitmap_properties(bitmap_options: D2D1_BITMAP_OPTIONS) -> D2D1_BITMAP_PROPERTIES1 {
    bitmap_properties_with_format(DXGI_FORMAT_B8G8R8A8_UNORM, bitmap_options)
}

fn bitmap_properties_with_format(
    format: DXGI_FORMAT,
    bitmap_options: D2D1_BITMAP_OPTIONS,
) -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: bitmap_options,
        ..Default::default()
    }
}

fn probe_rgba_bitmap_support(context: &ID2D1DeviceContext) -> bool {
    let pixel = [0u8; 4];
    let properties =
        bitmap_properties_with_format(DXGI_FORMAT_R8G8B8A8_UNORM, D2D1_BITMAP_OPTIONS_NONE);
    unsafe {
        context
            .CreateBitmap(
                D2D_SIZE_U {
                    width: 1,
                    height: 1,
                },
                Some(pixel.as_ptr().cast()),
                4,
                &properties,
            )
            .is_ok()
    }
}

fn point(value: (f32, f32)) -> Vector2 {
    Vector2::new(value.0, value.1)
}

fn color(value: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(value.r) / 255.0,
        g: f32::from(value.g) / 255.0,
        b: f32::from(value.b) / 255.0,
        a: f32::from(value.a) / 255.0,
    }
}

fn d2d_rect(rect: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.left(),
        right: rect.right(),
        top: rect.top(),
        bottom: rect.bottom(),
    }
}

fn round_rect(rect: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    let radius = radius.min(rect.width.min(rect.height) / 2.0).max(0.0);
    D2D1_ROUNDED_RECT {
        rect: d2d_rect(rect),
        radiusX: radius,
        radiusY: radius,
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice, IDXGISurface};
    use windows::core::Interface;

    use super::*;

    fn warp_painter(
        width: u32,
        height: u32,
    ) -> (
        windows::Win32::Graphics::Direct3D11::ID3D11Device,
        windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
        ID3D11Texture2D,
        D2dPainter,
    ) {
        let mut device = None;
        let mut immediate = None;
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut immediate),
            )
            .expect("WARP D3D11 device");
        }
        let device = device.expect("device");
        let immediate = immediate.expect("immediate context");
        let dxgi: IDXGIDevice = device.cast().expect("dxgi");
        let mut painter = D2dPainter::new(&dxgi).expect("painter");
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut rt: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&tex_desc, None, Some(&mut rt)) }.expect("render target");
        let rt = rt.expect("rt");
        let surface: IDXGISurface = rt.cast().expect("surface");
        painter.bind(&surface).expect("bind");
        (device, immediate, rt, painter)
    }

    #[test]
    fn shared_gradient_matches_cpu_after_stretch_and_style_switch() {
        use dock_core::{BackgroundStyle, theme::ResolvedTheme};
        use dock_engine::surfaces::Surface;
        let (width, height) = (420, 100);
        let (device, immediate, rt, mut painter) = warp_painter(width, height);
        let mut software =
            dock_render::Renderer::with_text_backend(std::sync::Arc::new(dock_render::NoText));
        // The native host already paints the body. The recovery path
        // must supply its own pigment when no backdrop is available.
        for (style, native_body) in [
            (BackgroundStyle::LiquidLite, false),
            (BackgroundStyle::ModernGlass, false),
            (BackgroundStyle::Aurora, false),
            (BackgroundStyle::LiquidGlass, true),
            (BackgroundStyle::LiquidGlass, false),
        ] {
            for w in [210., 370., 252.] {
                let mut frame = DockFrame::new(width, height);
                let surface = Surface {
                    rect: Rect::new(20., 14., w, 72.),
                    radius: 26.,
                    scale: 1.25,
                    theme: ResolvedTheme::Dark,
                    opacity: 0.75,
                    accent: Color::rgb(56, 147, 237),
                };
                if !native_body {
                    surface.paint(&mut frame, style);
                }
                surface.finish(&mut frame, style, true);
                let cpu = software.render_frame(&frame).unwrap();
                painter.draw(&frame).unwrap();
                let gpu = read_rt_pixels(&device, &immediate, &rt, width, height);
                for x in [65, (w / 2.) as u32 + 20, w as u32 - 23] {
                    for y in [8, 24, 48, 79] {
                        let i = 4 * (y * width + x) as usize;
                        let p = cpu.pixel(x, y).unwrap();
                        for (a, b) in
                            gpu[i..i + 4]
                                .iter()
                                .zip([p.blue(), p.green(), p.red(), p.alpha()])
                        {
                            assert!(
                                a.abs_diff(b) <= 3,
                                "material {style:?}, native={native_body} ({x},{y}) {a} vs {b}"
                            );
                        }
                    }
                }
                if style == BackgroundStyle::LiquidGlass {
                    let alpha = |x: u32, y: u32| gpu[4 * (y * width + x) as usize + 3];
                    assert!(alpha(65, 14) > alpha(w as u32 - 23, 14));
                    assert!(alpha(65, 85) < alpha(w as u32 - 23, 85));
                    if native_body {
                        for y in 18..82 {
                            assert_eq!(alpha(103, y), 0, "full-width band at row {y}");
                        }
                    } else {
                        assert!((228..=235).contains(&alpha(103, 48)));
                    }
                }
                assert!(painter.ramps.len() <= 12);
            }
        }
    }

    #[test]
    fn texture_budget_accounting_lru_and_warm_hidden_trim() {
        let (_device, _immediate, _rt, mut painter) = warp_painter(128, 128);
        let a = Arc::new(Pixmap::new(64, 64).unwrap());
        let b = Arc::new(Pixmap::new(64, 64).unwrap());
        let c = Arc::new(Pixmap::new(64, 64).unwrap());
        let bytes = 64 * 64 * 4;

        let make_frame = |items: &[&Arc<Pixmap>]| {
            let mut frame = DockFrame::new(128, 128);
            for pixels in items {
                frame.commands.push(DrawCommand::Bitmap {
                    pixels: Arc::clone(pixels),
                    src_rect: None,
                    transform: Transform::identity(),
                    opacity: 1.0,
                });
            }
            frame
        };

        painter.draw(&make_frame(&[&a])).unwrap();
        assert_eq!(painter.texture_bytes, bytes);
        painter.draw(&make_frame(&[&b])).unwrap();
        painter.draw(&make_frame(&[&c])).unwrap();
        assert_eq!(painter.texture_bytes, bytes * 3);

        // Evict strictly older textures first; current-tick texture `c` survives.
        painter.evict_textures_to_budget(bytes);
        assert_eq!(painter.texture_bytes, bytes);
        assert!(painter.textures.contains_key(&(Arc::as_ptr(&c) as usize)));

        // Re-upload `a` and `b`, then confirm warm hidden trim retains MRU subset <= budget.
        painter.draw(&make_frame(&[&a])).unwrap();
        painter.draw(&make_frame(&[&b])).unwrap();
        assert_eq!(painter.texture_bytes, bytes * 3);
        painter.trim_hidden_warm(bytes * 2);
        assert_eq!(painter.texture_bytes, bytes * 2);
        assert!(painter.textures.contains_key(&(Arc::as_ptr(&b) as usize)));
        assert!(painter.textures.contains_key(&(Arc::as_ptr(&a) as usize)));
        assert!(!painter.textures.contains_key(&(Arc::as_ptr(&c) as usize)));

        // Dropping source Arcs frees tracked bytes on prune.
        drop(a);
        painter.prune_dead_textures();
        assert_eq!(painter.texture_bytes, bytes);

        painter.discard_textures();
        assert_eq!(painter.texture_bytes, 0);
        assert!(painter.textures.is_empty());
        painter.unbind();
    }

    fn read_rt_pixels(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        immediate: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
        rt: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { rt.GetDesc(&mut tex_desc) };
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..tex_desc
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
            .expect("staging");
        let staging = staging.expect("staging");
        let mut out = vec![0u8; (width * height * 4) as usize];
        unsafe {
            immediate.CopyResource(&staging, rt);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            immediate
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map staging");
            let pitch = mapped.RowPitch as usize;
            let bytes =
                std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * height as usize);
            for y in 0..height as usize {
                let row = &bytes[y * pitch..y * pitch + width as usize * 4];
                out[y * width as usize * 4..(y + 1) * width as usize * 4].copy_from_slice(row);
            }
            immediate.Unmap(&staging, 0);
        }
        out
    }

    fn centroid(pixels: &[u8], width: u32, height: u32) -> (f64, f64, f64) {
        let (mut sum_a, mut sum_x, mut sum_y) = (0.0f64, 0.0f64, 0.0f64);
        for y in 0..height as usize {
            for x in 0..width as usize {
                let a = f64::from(pixels[(y * width as usize + x) * 4 + 3]);
                if a > 0.0 {
                    sum_a += a;
                    sum_x += (x as f64 + 0.5) * a;
                    sum_y += (y as f64 + 0.5) * a;
                }
            }
        }
        (sum_x / sum_a, sum_y / sum_a, sum_a)
    }

    #[test]
    fn cached_shadow_matches_direct_blur_at_fractional_positions_and_alphas() {
        let (width, height) = (220u32, 180u32);
        let (device, immediate, rt, mut painter) = warp_painter(width, height);
        for (rect, alpha) in [
            (Rect::new(52.3, 44.7, 84.0, 42.0), 60),
            (Rect::new(58.6, 51.2, 84.0, 42.0), 130),
            (Rect::new(64.0, 48.0, 84.0, 42.0), 255),
        ] {
            let fill = Color::rgba(12, 18, 24, alpha);
            let mut frame = DockFrame::new(width, height);
            frame.commands.push(DrawCommand::Shadow {
                rect,
                radius: 11.0,
                blur: 12.0,
                offset: 3.0,
                color: fill,
            });
            painter.draw(&frame).expect("cached shadow");
            let cached = read_rt_pixels(&device, &immediate, &rt, width, height);

            let target = painter.target.clone().unwrap();
            painter.shadow_pending = false;
            unsafe {
                painter.context.SetTarget(&target);
                painter.context.BeginDraw();
                painter.context.SetTransform(&Matrix3x2::identity());
                painter.context.Clear(None);
                let res = painter.shadow_direct(rect.translate(0.0, 3.0), 11.0, 12.0, fill);
                let end = painter.context.EndDraw(None, None);
                painter.context.SetTarget(None::<&ID2D1Image>);
                if let Some(s) = &painter.shadow {
                    s.SetInput(0, None::<&ID2D1Image>, true);
                }
                res.and(end).expect("direct shadow");
            }
            let direct = read_rt_pixels(&device, &immediate, &rt, width, height);
            let max_diff = cached
                .iter()
                .zip(direct.iter())
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            assert!(max_diff <= 2, "alpha={alpha} max_diff={max_diff}");
            let (cx1, cy1, _) = centroid(&cached, width, height);
            let (cx2, cy2, _) = centroid(&direct, width, height);
            assert!((cx1 - cx2).abs() < 0.5 && (cy1 - cy2).abs() < 0.5);
        }
        painter.unbind();
    }

    #[test]
    fn multi_shadow_uses_cache_without_flushes_and_evicts_lru() {
        let (_device, _immediate, _rt, mut painter) = warp_painter(260, 200);
        let mut frame = DockFrame::new(260, 200);
        for (i, (w, h)) in [(60.0, 40.0), (80.0, 32.0), (96.0, 30.0)]
            .into_iter()
            .enumerate()
        {
            frame.commands.push(DrawCommand::Shadow {
                rect: Rect::new(20.0 + i as f32 * 40.0, 40.0, w, h),
                radius: 10.0,
                blur: 10.0,
                offset: 3.0,
                color: Color::rgba(0, 0, 0, 140),
            });
        }
        painter.draw(&frame).unwrap();
        assert_eq!(painter.shadow_flushes, 0);
        assert_eq!(painter.shadow_cache_misses, 3);
        assert_eq!(painter.shadow_cache_hits, 0);

        painter.draw(&frame).unwrap();
        assert_eq!(painter.shadow_flushes, 0);
        assert_eq!(painter.shadow_cache_hits, 3);

        for i in 0..12 {
            let mut single = DockFrame::new(260, 200);
            single.commands.push(DrawCommand::Shadow {
                rect: Rect::new(40.0, 40.0, 40.0 + i as f32 * 4.0, 30.0),
                radius: 8.0,
                blur: 10.0,
                offset: 2.0,
                color: Color::rgba(0, 0, 0, 120),
            });
            painter.draw(&single).unwrap();
        }
        assert_eq!(painter.shadow_flushes, 0);
        assert!(painter.shadow_cache.len() <= MAX_SHADOW_CACHE_ENTRIES);
        assert!(painter.shadow_cache_bytes <= MAX_SHADOW_CACHE_BYTES);

        painter.trim_deep();
        assert!(painter.shadow_cache.is_empty());
        assert_eq!(painter.shadow_cache_bytes, 0);
        painter.unbind();
    }

    #[test]
    fn partial_clear_two_back_buffers_matches_full_clear_bit_exact() {
        let (width, height) = (240u32, 180u32);
        let (device, immediate, rt_ref, mut painter) = warp_painter(width, height);
        let make_rt = || {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut rt: Option<ID3D11Texture2D> = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut rt)) }.expect("rt");
            rt.expect("rt")
        };
        let rts = [make_rt(), make_rt()];
        let surfaces: [IDXGISurface; 2] = [
            rts[0].cast().expect("surface 0"),
            rts[1].cast().expect("surface 1"),
        ];
        let ref_surface: IDXGISurface = rt_ref.cast().expect("ref surface");

        let mut buffer_bounds: [Option<Rect>; 2] = [None; 2];
        let mut slot = 0usize;
        let mut full_remaining = 2u8;

        let make_frame = |rect: Option<Rect>, tooltip: bool, clip_bottom: Option<f32>| {
            let mut frame = DockFrame::new(width, height);
            frame.clip_bottom = clip_bottom;
            if let Some(r) = rect {
                frame.commands.push(DrawCommand::Fill {
                    rect: r,
                    radius: 8.0,
                    color: Color::rgba(40, 120, 220, 210),
                });
                if tooltip {
                    let bubble = Rect::new(r.x + 10.0, r.y - 36.0, 72.0, 24.0);
                    frame.commands.push(DrawCommand::Shadow {
                        rect: bubble,
                        radius: 12.0,
                        blur: 10.0,
                        offset: 3.0,
                        color: Color::rgba(0, 0, 0, 120),
                    });
                    frame.commands.push(DrawCommand::Fill {
                        rect: bubble,
                        radius: 12.0,
                        color: Color::rgba(255, 255, 255, 230),
                    });
                }
            }
            // Also include a zero-alpha no-op command to exercise culling.
            frame.commands.push(DrawCommand::Fill {
                rect: Rect::new(0.0, 0.0, 100.0, 100.0),
                radius: 0.0,
                color: Color::TRANSPARENT,
            });
            frame
        };

        let frames = [
            make_frame(Some(Rect::new(20.0, 100.0, 90.0, 48.0)), false, None),
            make_frame(Some(Rect::new(40.0, 100.0, 90.0, 48.0)), false, None),
            make_frame(Some(Rect::new(80.0, 100.0, 90.0, 48.0)), true, None),
            make_frame(Some(Rect::new(90.0, 110.0, 60.0, 32.0)), false, None),
            // Clip lower portion while old pixels existed below clip_bottom two frames ago!
            make_frame(
                Some(Rect::new(40.0, 100.0, 120.0, 60.0)),
                false,
                Some(122.0),
            ),
            make_frame(Some(Rect::new(40.0, 100.0, 120.0, 60.0)), true, None),
            make_frame(None, false, None),
            make_frame(None, false, None),
            make_frame(None, false, None),
            make_frame(Some(Rect::new(12.0, 90.0, 110.0, 50.0)), true, None),
        ];

        for (step, frame) in frames.iter().enumerate() {
            let current_bounds = frame.painted_bounds();
            let (clear_rect, skip_clear) = if full_remaining > 0 {
                (None, false)
            } else {
                compute_partial_clear_rect(buffer_bounds[slot], current_bounds, width, height)
            };
            painter.bind(&surfaces[slot]).expect("bind slot");
            painter
                .draw_with_clear(frame, clear_rect, skip_clear)
                .expect("partial draw");
            let actual = read_rt_pixels(&device, &immediate, &rts[slot], width, height);

            painter.bind(&ref_surface).expect("bind ref");
            painter.draw(frame).expect("full draw");
            let expected = read_rt_pixels(&device, &immediate, &rt_ref, width, height);

            assert_eq!(actual, expected, "frame {step} slot {slot} diverged");
            buffer_bounds[slot] = current_bounds;
            slot ^= 1;
            full_remaining = full_remaining.saturating_sub(1);
        }
        painter.unbind();
    }

    #[test]
    fn d2d_shadow_centers_at_target_rect_plus_offset() {
        let width = 200u32;
        let height = 160u32;
        let mut device = None;
        let mut immediate = None;
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut immediate),
            )
            .expect("WARP D3D11 device");
        }
        let device = device.expect("device");
        let immediate = immediate.expect("immediate context");
        let dxgi: IDXGIDevice = device.cast().expect("dxgi");
        let mut painter = D2dPainter::new(&dxgi).expect("painter");

        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut rt: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&tex_desc, None, Some(&mut rt)) }.expect("render target");
        let rt = rt.expect("rt");
        let surface: IDXGISurface = rt.cast().expect("surface");
        painter.bind(&surface).expect("bind");

        let target_rect = Rect::new(60.0, 50.0, 80.0, 40.0);
        let offset_y = 6.0;
        let mut frame = DockFrame::new(width, height);
        frame.commands.push(DrawCommand::Shadow {
            rect: target_rect,
            radius: 10.0,
            blur: 14.0,
            offset: offset_y,
            color: Color::rgba(0, 0, 0, 220),
        });
        painter.draw(&frame).expect("draw shadow");
        painter.unbind();

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..tex_desc
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
            .expect("staging");
        let staging = staging.expect("staging");
        unsafe {
            immediate.CopyResource(&staging, &rt);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            immediate
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map staging");
            let pitch = mapped.RowPitch as usize;
            let bytes =
                std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * height as usize);
            let mut sum_a = 0.0f64;
            let mut sum_x = 0.0f64;
            let mut sum_y = 0.0f64;
            for y in 0..height as usize {
                let row = &bytes[y * pitch..y * pitch + width as usize * 4];
                for x in 0..width as usize {
                    let a = f64::from(row[x * 4 + 3]);
                    if a > 0.0 {
                        sum_a += a;
                        sum_x += (x as f64 + 0.5) * a;
                        sum_y += (y as f64 + 0.5) * a;
                    }
                }
            }
            immediate.Unmap(&staging, 0);
            assert!(sum_a > 100.0, "shadow should produce non-zero alpha");
            let cx = sum_x / sum_a;
            let cy = sum_y / sum_a;
            let expected_x = f64::from(target_rect.center().x);
            let expected_y = f64::from(target_rect.center().y + offset_y);
            assert!(
                (cx - expected_x).abs() < 1.5,
                "shadow X centroid {cx} diverged from expected {expected_x}"
            );
            assert!(
                (cy - expected_y).abs() < 1.5,
                "shadow Y centroid {cy} diverged from expected {expected_y}"
            );
        }
    }
}
