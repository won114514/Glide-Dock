//! Direct2D execution of the shared frame commands.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use dock_core::{Color, Rect};
use dock_render::{DockFrame, DrawCommand};
use tiny_skia::{Pixmap, Transform};
use windows::Win32::Foundation::E_UNEXPECTED;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::core::{Error, Result};
use windows_numerics::{Matrix3x2, Vector2};

pub(super) struct D2dPainter {
    context: ID2D1DeviceContext,
    shadow_context: ID2D1DeviceContext,
    target: Option<ID2D1Bitmap1>,
    factory: ID2D1Factory,
    solid: ID2D1SolidColorBrush,
    round_cap: ID2D1StrokeStyle,
    gradients: Vec<([Color; 2], ID2D1LinearGradientBrush)>,
    glow: Option<([u8; 3], ID2D1RadialGradientBrush)>,
    shadow: ID2D1Effect,
    dock_shadow_effect: ID2D1Effect,
    shadow_source: Option<(D2D_SIZE_U, ID2D1Bitmap1)>,
    dock_shadow: Option<DockShadowCache>,
    shadow_pending: bool,
    polygons: Vec<([i32; 8], u8, ID2D1PathGeometry)>,
    textures: HashMap<usize, Texture>,
    upload: Vec<u8>,
}

struct DockShadowCache {
    width_bits: u32,
    height_bits: u32,
    radius_bits: u32,
    blur_bits: u32,
    color: Color,
    pad: f32,
    bitmap_width: f32,
    bitmap_height: f32,
    bitmap: ID2D1Bitmap1,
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
            let shadow_context = device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            context.SetDpi(96.0, 96.0);
            shadow_context.SetDpi(96.0, 96.0);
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
            let shadow = context.CreateEffect(&CLSID_D2D1GaussianBlur)?;
            let dock_shadow_effect = shadow_context.CreateEffect(&CLSID_D2D1GaussianBlur)?;
            Ok(Self {
                context,
                shadow_context,
                target: None,
                factory,
                solid,
                round_cap,
                gradients: Vec::new(),
                glow: None,
                shadow,
                dock_shadow_effect,
                shadow_source: None,
                dock_shadow: None,
                shadow_pending: false,
                polygons: Vec::new(),
                textures: HashMap::new(),
                upload: Vec::new(),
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
        self.textures
            .retain(|_, texture| texture.source.strong_count() != 0);
        let context = self.context.clone();
        let target = self
            .target
            .as_ref()
            .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
        self.shadow_pending = false;
        unsafe {
            context.SetTarget(target);
            context.BeginDraw();
            context.SetTransform(&Matrix3x2::identity());
            context.Clear(None);
        }
        let result = frame
            .commands
            .iter()
            .try_for_each(|command| self.draw_command(command));
        // End the batch and release the context binding even if an individual
        // command failed. The cached bitmap is released separately on resize.
        let end = unsafe { context.EndDraw(None, None) };
        unsafe {
            context.SetTarget(None::<&ID2D1Image>);
            self.shadow.SetInput(0, None::<&ID2D1Image>, true);
        }
        result.and(end)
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
                DrawCommand::Vertical {
                    rect,
                    radius,
                    top,
                    bottom,
                } => {
                    let brush = self.gradient(top, bottom)?;
                    brush.SetStartPoint(Vector2::new(rect.x, rect.y));
                    brush.SetEndPoint(Vector2::new(rect.x, rect.bottom()));
                    self.context
                        .FillRoundedRectangle(&round_rect(rect, radius), &brush);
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
                    dock,
                } => {
                    let translated = rect.translate(0.0, offset);
                    if dock {
                        self.draw_dock_shadow(translated, radius, blur, fill)?;
                    } else {
                        self.shadow(translated, radius, blur, fill)?;
                    }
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

    fn gradient(&mut self, top: Color, bottom: Color) -> Result<ID2D1LinearGradientBrush> {
        let key = [top, bottom];
        if let Some((_, brush)) = self.gradients.iter().find(|(colors, _)| *colors == key) {
            return Ok(brush.clone());
        }
        let stops = [gradient_stop(0.0, top), gradient_stop(1.0, bottom)];
        let brush = unsafe {
            let stops = gradient_stops(&self.context, &stops)?;
            self.context.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2::new(0.0, 0.0),
                    endPoint: Vector2::new(0.0, 1.0),
                },
                None,
                &stops,
            )?
        };
        if self.gradients.len() >= 8 {
            self.gradients.remove(0);
        }
        self.gradients.push((key, brush.clone()));
        Ok(brush)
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

    fn draw_dock_shadow(&mut self, rect: Rect, radius: f32, blur: f32, fill: Color) -> Result<()> {
        if fill.a == 0 || rect.width <= 0.0 || rect.height <= 0.0 {
            return Ok(());
        }
        let width_bits = rect.width.to_bits();
        let height_bits = rect.height.to_bits();
        let radius_bits = radius.to_bits();
        let blur_bits = blur.to_bits();
        let cache_hit = self.dock_shadow.as_ref().is_some_and(|cache| {
            cache.width_bits == width_bits
                && cache.height_bits == height_bits
                && cache.radius_bits == radius_bits
                && cache.blur_bits == blur_bits
                && cache.color == fill
        });
        if !cache_hit {
            if self.shadow_pending {
                unsafe { self.context.Flush(None, None) }?;
                self.shadow_pending = false;
            }
            let sigma = blur.max(1.0) / 2.0;
            let pad = (sigma * 3.0).ceil() + 4.0;
            let width = (rect.width.ceil() + 2.0 * pad).max(1.0) as u32;
            let height = (rect.height.ceil() + 2.0 * pad).max(1.0) as u32;
            let size = D2D_SIZE_U { width, height };
            let source = self.ensure_shadow_source(size)?;
            let target_props = bitmap_properties(D2D1_BITMAP_OPTIONS_TARGET);
            let cached = unsafe {
                self.shadow_context
                    .CreateBitmap(size, None, 0, &target_props)
            }?;
            let local = Rect::new(pad, pad, rect.width, rect.height);
            let brush = &self.solid;
            let offscreen = &self.shadow_context;
            unsafe {
                offscreen.SetTarget(&source);
                offscreen.BeginDraw();
                offscreen.Clear(None);
                brush.SetColor(&color(fill));
                offscreen.FillRoundedRectangle(&round_rect(local, radius), brush);
                let pass1 = offscreen.EndDraw(None, None);
                offscreen.SetTarget(None::<&ID2D1Image>);
                pass1?;

                self.dock_shadow_effect.SetInput(0, &source, true);
                self.dock_shadow_effect.SetValue(
                    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                    D2D1_PROPERTY_TYPE_FLOAT,
                    &sigma.to_ne_bytes(),
                )?;
                let output = self.dock_shadow_effect.GetOutput()?;
                let src_bounds = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: width as f32,
                    bottom: height as f32,
                };
                offscreen.SetTarget(&cached);
                offscreen.BeginDraw();
                offscreen.Clear(None);
                offscreen.DrawImage(
                    &output,
                    Some(&Vector2::new(0.0, 0.0)),
                    Some(&src_bounds),
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
                let pass2 = offscreen.EndDraw(None, None);
                offscreen.SetTarget(None::<&ID2D1Image>);
                self.dock_shadow_effect
                    .SetInput(0, None::<&ID2D1Image>, true);
                pass2?;
            }
            self.dock_shadow = Some(DockShadowCache {
                width_bits,
                height_bits,
                radius_bits,
                blur_bits,
                color: fill,
                pad,
                bitmap_width: width as f32,
                bitmap_height: height as f32,
                bitmap: cached,
            });
        }
        if let Some(cache) = &self.dock_shadow {
            let dest = D2D_RECT_F {
                left: rect.x - cache.pad,
                top: rect.y - cache.pad,
                right: rect.x - cache.pad + cache.bitmap_width,
                bottom: rect.y - cache.pad + cache.bitmap_height,
            };
            unsafe {
                self.context.DrawBitmap(
                    &cache.bitmap,
                    Some(&dest),
                    1.0,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                );
            }
        }
        Ok(())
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
        let properties = bitmap_properties(D2D1_BITMAP_OPTIONS_TARGET);
        let source = unsafe {
            self.shadow_context
                .CreateBitmap(alloc_size, None, 0, &properties)
        }?;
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
        let brush = &self.solid;
        let target = &self.shadow_context;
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

            self.shadow.SetInput(0, &source, true);
            self.shadow.SetValue(
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                D2D1_PROPERTY_TYPE_FLOAT,
                &sigma.to_ne_bytes(),
            )?;
            let output = self.shadow.GetOutput()?;
            let bounds = self.context.GetImageLocalBounds(&output)?;
            let origin = Vector2::new(absolute.X + bounds.left, absolute.Y + bounds.top);
            self.context.DrawImage(
                &output,
                Some(&origin),
                None,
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
                self.upload.clear();
                self.upload.reserve(pixels.data().len());
                for &[r, g, b, a] in pixels.data().as_chunks::<4>().0 {
                    self.upload.extend_from_slice(&[b, g, r, a]);
                }
                let properties = bitmap_properties(D2D1_BITMAP_OPTIONS_NONE);
                let bitmap = unsafe {
                    self.context.CreateBitmap(
                        D2D_SIZE_U {
                            width: pixels.width(),
                            height: pixels.height(),
                        },
                        Some(self.upload.as_ptr().cast()),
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
                if self.upload.capacity() > 65_536 {
                    self.upload = Vec::new();
                } else {
                    self.upload.clear();
                }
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
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: bitmap_options,
        ..Default::default()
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
