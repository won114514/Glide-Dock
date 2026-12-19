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

pub(super) struct D2dPainter {
    device: ID2D1Device,
    context: ID2D1DeviceContext,
    shadow_context: Option<ID2D1DeviceContext>,
    target: Option<ID2D1Bitmap1>,
    factory: ID2D1Factory,
    solid: ID2D1SolidColorBrush,
    round_cap: ID2D1StrokeStyle,
    glow: Option<([u8; 3], ID2D1RadialGradientBrush)>,
    shadow: Option<ID2D1Effect>,
    shadow_source: Option<(D2D_SIZE_U, ID2D1Bitmap1)>,
    shadow_pending: bool,
    polygons: Vec<([i32; 8], u8, ID2D1PathGeometry)>,
    textures: HashMap<usize, Texture>,
    upload: Vec<u8>,
    icon_format: DXGI_FORMAT,
    frame_count: u32,
}

struct Texture {
    source: Weak<Pixmap>,
    bitmap: ID2D1Bitmap1,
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
                target: None,
                factory,
                solid,
                round_cap,
                glow: None,
                shadow: None,
                shadow_source: None,
                shadow_pending: false,
                polygons: Vec::new(),
                textures: HashMap::new(),
                upload: Vec::new(),
                icon_format,
                frame_count: 0,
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

    pub(super) fn draw(&mut self, frame: &DockFrame) -> Result<()> {
        self.frame_count = self.frame_count.wrapping_add(1);
        if self.frame_count.is_multiple_of(64) {
            self.prune_dead_textures();
        }
        let target = self
            .target
            .as_ref()
            .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
        self.shadow_pending = false;
        let clipped = frame
            .clip_bottom
            .filter(|&bottom| bottom < frame.height as f32);
        unsafe {
            self.context.SetTarget(target);
            self.context.BeginDraw();
            self.context.SetTransform(&Matrix3x2::identity());
            self.context.Clear(None);
            if let Some(bottom) = clipped {
                self.context.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: frame.width as f32,
                        bottom: bottom.max(0.0),
                    },
                    D2D1_ANTIALIAS_MODE_ALIASED,
                );
            }
        }
        let result = frame
            .commands
            .iter()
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
        result.and(end)
    }

    pub(super) fn discard_textures(&mut self) {
        self.textures = HashMap::new();
        self.trim_deep();
    }

    /// Releases auxiliary GPU pipelines/effects on deep idle while keeping live
    /// icon textures intact when the dock stays visible.
    pub(super) fn trim_deep(&mut self) {
        self.trim();
        self.polygons = Vec::new();
        self.shadow_context = None;
        self.shadow = None;
        self.glow = None;
    }

    /// Releases transient scratch buffers and expired texture entries on idle
    /// while preserving live icon bitmaps, polygons, and cached dock shadow.
    pub(super) fn prune_dead_textures(&mut self) {
        self.textures
            .retain(|_, texture| texture.source.strong_count() != 0);
    }

    pub(super) fn trim(&mut self) {
        self.shadow_source = None;
        if self.upload.capacity() > UPLOAD_KEEP_CAP_BYTES {
            self.upload = Vec::new();
        } else {
            self.upload.clear();
        }
        self.textures
            .retain(|_, texture| texture.source.strong_count() != 0);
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
                    transform,
                    opacity,
                } => {
                    self.bitmap(pixels, transform, opacity)?;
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
            let geometry = if let Some((_, _, cached)) = self
                .polygons
                .iter()
                .find(|(k, cached_len, _)| *k == key && *cached_len == len)
            {
                cached.clone()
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
                self.polygons.push((key, len, geometry.clone()));
                geometry
            };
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
                    .FillGeometry(&geometry, &self.solid, None::<&ID2D1Brush>);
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
        let brush = match &self.glow {
            Some((key, brush)) if *key == rgb => brush.clone(),
            _ => {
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
                self.glow = Some((rgb, brush.clone()));
                brush
            }
        };
        let outer = (rect.width.max(rect.height) / 2.0 + spread).max(1.0);
        unsafe {
            brush.SetCenter(Vector2::new(rect.center().x, rect.center().y));
            brush.SetRadiusX(outer);
            brush.SetRadiusY(outer);
            brush.SetOpacity(0.55 * strength.clamp(0.0, 1.0) * (f32::from(fill.a) / 255.0));
            self.context
                .FillRectangle(&d2d_rect(rect.inset(-spread)), &brush);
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

    fn shadow(&mut self, rect: Rect, radius: f32, blur: f32, fill: Color) -> Result<()> {
        // A compact GPU scratch bitmap keeps gaussian blur off the large
        // transparent headroom reserved for the menu. Reuse its allocation.
        if self.shadow_pending {
            // Finish the previous use before changing the reusable input.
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

    fn bitmap(&mut self, pixels: &Arc<Pixmap>, transform: Transform, opacity: f32) -> Result<()> {
        if opacity <= 0.001 {
            return Ok(());
        }
        let key = Arc::as_ptr(pixels) as usize;
        let cached = self.textures.get(&key).and_then(|texture| {
            let source = texture.source.upgrade()?;
            Arc::ptr_eq(&source, pixels).then(|| texture.bitmap.clone())
        });
        let bitmap = match cached {
            Some(bitmap) => bitmap,
            None => {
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
                self.textures.insert(
                    key,
                    Texture {
                        source: Arc::downgrade(pixels),
                        bitmap: bitmap.clone(),
                    },
                );
                bitmap
            }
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
            self.context
                .DrawBitmap(&bitmap, None, opacity, interpolation, None, None);
            self.context.SetTransform(&Matrix3x2::identity());
        }
        Ok(())
    }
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
