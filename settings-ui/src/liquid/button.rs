//! Local, high resolution SVG coverage for the three title buttons.
//! Each source is rasterized once, then sampled with the glass at its
//! final device scale. The centre and the rim magnify at different rates.
use super::{Control, Lens};
use gpui::{App, AssetSource, Global, RenderImage};
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
struct Sources(HashMap<&'static str, Arc<RenderImage>>);
impl Global for Sources {}

pub(super) fn source(icon: &'static str, cx: &mut App) -> Option<Arc<RenderImage>> {
    if let Some(mask) = cx.default_global::<Sources>().0.get(icon) {
        return Some(mask.clone());
    }
    let svg = crate::assets::Assets.load(icon).ok()??;
    let mask = cx.svg_renderer().render_single_frame(&svg, 3.).ok()?;
    cx.default_global::<Sources>().0.insert(icon, mask.clone());
    Some(mask)
}

pub(super) fn refract_icon(pixels: &mut image::RgbaImage, mask: &RenderImage, lens: Lens) {
    let Control::Button { icon_size, ink, .. } = lens.control else {
        return;
    };
    let Some(bytes) = mask.as_bytes(0) else {
        return;
    };
    let size = mask.size(0);
    let (w, h) = (size.width.0 as usize, size.height.0 as usize);
    let ink = ink.to_rgb();
    let channels = [ink.b, ink.g, ink.r];
    let cx = pixels.width() as f32 * 0.5;
    let cy = pixels.height() as f32 * 0.5;
    let extent = icon_size * lens.scale;
    let sample = |x: f32, y: f32| {
        let radial = 4. * (x * x + y * y);
        let zoom = 1. + lens.inflation * (0.08 + 0.10 * radial.min(1.));
        let u = (0.5 + x / zoom) * w as f32;
        let v = (0.5 + y / zoom) * h as f32;
        if u < 0. || v < 0. || u >= w as f32 || v >= h as f32 {
            return 0.;
        }
        bytes[4 * (v as usize * w + u as usize) + 3] as f32 / 255.
    };
    // Integrate only the tiny area occupied by the mark. The existing
    // SVG paths stay centred even when the window spans fractional DPI.
    let range = |center: f32| {
        let radius = (0.55 * extent).min(center);
        (center - radius) as u32..(center + radius).ceil() as u32
    };
    for j in range(cy) {
        for i in range(cx) {
            let mut coverage = 0.;
            for dy in [0.125, 0.375, 0.625, 0.875] {
                for dx in [0.125, 0.375, 0.625, 0.875] {
                    coverage +=
                        sample((i as f32 + dx - cx) / extent, (j as f32 + dy - cy) / extent);
                }
            }
            let k = coverage * (ink.a / 16.);
            if k == 0. {
                continue;
            }
            let pixel = &mut pixels.get_pixel_mut(i, j).0;
            let base = (pixel[3] as f32 / 255.) * (1. - k);
            let alpha = k + base;
            for c in 0..3 {
                pixel[c] =
                    ((channels[c] * 255. * k + pixel[c] as f32 * base) / alpha).round() as u8;
            }
            pixel[3] = (255. * alpha).round() as u8;
        }
    }
}
