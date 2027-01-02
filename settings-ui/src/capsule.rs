//! Each control owns its outline. Focus changes the field width, while a
//! held dismiss button expands around its own centre without moving the field.
use crate::{assets, theme::Theme};
use gpui::{prelude::*, *};
use std::{cell::RefCell, rc::Rc, sync::Arc};

#[derive(Clone, Copy, PartialEq)]
pub enum Shape {
    Search,
    Dismiss,
    Compact,
}

#[derive(Clone, Copy, PartialEq)]
struct Key {
    shape: Shape,
    width: u32,
    height: u32,
    scale: f32,
    dark: bool,
    phase: u8,
}

type Slot = Rc<RefCell<Option<(Key, Arc<RenderImage>)>>>;
#[derive(Default)]
pub struct Cache([Slot; 3]);

impl Cache {
    /// Keep just the current texture for each silhouette. Pointer movement
    /// over the rest of the page reuses the same atlas entries.
    pub fn surface(
        &self,
        shape: Shape,
        theme: Theme,
        phase: f32,
        scroll: Option<ScrollHandle>,
    ) -> impl IntoElement + use<> {
        let slot = self.0[shape as usize].clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                // Match texture and destination extents at fractional
                // scale, especially when the dismiss button is growing.
                let bounds = window.pixel_snap_bounds(bounds);
                let scale = window.scale_factor().clamp(0.5, 4.);
                let key = Key {
                    shape,
                    scale,
                    dark: theme.dark,
                    width: (f32::from(bounds.size.width) * scale).round() as u32,
                    height: (f32::from(bounds.size.height) * scale).round() as u32,
                    phase: (phase.clamp(0., 1.) * 36.).round() as u8,
                };
                let mut cached = slot.borrow_mut();
                if cached.as_ref().is_none_or(|(k, _)| *k != key) {
                    let Some(image) = key.render() else { return };
                    if let Some((_, old)) = cached.replace((key, image)) {
                        let _ = window.drop_image(old);
                    }
                }
                if let Some((_, image)) = cached.as_ref() {
                    #[cfg(target_os = "windows")]
                    if let Some(scroll) = &scroll
                        && scroll.offset().y < px(0.)
                        && key.radius() > 1.
                    {
                        // Wide search stays on the uniform sidebar. Only
                        // the narrow overlay can cross scrolling content.
                        let radius = px(key.radius());
                        let half_width = radius + px(key.straight());
                        let half = point(half_width, radius);
                        window.paint_glass_backdrop(
                            Bounds::from_corners(bounds.center() - half, bounds.center() + half),
                            px(0.),
                            radius,
                            px(2. + 1.75 * phase),
                        );
                    }
                    #[cfg(not(target_os = "windows"))]
                    let _ = &scroll;
                    let _ = window.paint_image(
                        bounds,
                        bounds,
                        Corners::default(),
                        image.clone(),
                        0,
                        false,
                    );
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

impl Key {
    fn radius(&self) -> f32 {
        let half = self.height as f32 / self.scale * 0.5;
        let radius = match self.shape {
            Shape::Search => half - 4.,
            Shape::Compact | Shape::Dismiss => half - 3. + 2. * self.phase as f32 / 36.,
        };
        radius
            .min(self.width as f32 / self.scale * 0.5 - 1.)
            .max(0.)
    }

    fn straight(&self) -> f32 {
        if self.shape == Shape::Search {
            (self.width as f32 / self.scale * 0.5 - self.radius() - 1.).max(0.)
        } else {
            0.
        }
    }

    fn distance(&self, x: f32, y: f32) -> f32 {
        let dx = ((x - self.width as f32 * 0.5 / self.scale).abs() - self.straight()).max(0.);
        let dy = y - self.height as f32 * 0.5 / self.scale;
        (dx * dx + dy * dy).sqrt() - self.radius()
    }

    fn render(self) -> Option<Arc<RenderImage>> {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 || w > 8192 || h > 256 {
            return None;
        }
        let mut bytes = vec![0; (w * h * 4) as usize];
        let lift = self.phase as f32 / 36.;
        // The caps mirror one another. In the wide search field every
        // column between them has the same profile, even while resizing.
        let half = w.div_ceil(2);
        let end = if self.shape == Shape::Search {
            half.min(((self.radius() + 1.) * self.scale).ceil() as u32)
        } else {
            half
        };
        for row in 0..h {
            let y = (row as f32 + 0.5) / self.scale;
            let vertical = 2. * (row as f32 + 0.5) / h as f32 - 1.;
            let bytes = &mut bytes[(row * w * 4) as usize..((row + 1) * w * 4) as usize];
            let sample = |col| {
                let x = (col as f32 + 0.5) / self.scale;
                let pixel = crate::liquid::clear_glass(
                    -self.distance(x, y),
                    vertical,
                    self.scale,
                    lift,
                    self.dark,
                );
                pixel.map(|value| (value * 255.).round() as u8)
            };
            let pixels = bytes.as_chunks_mut::<4>().0;
            for col in 0..end {
                let pixel = sample(col);
                pixels[col as usize] = pixel;
                pixels[(w - col - 1) as usize] = pixel;
            }
            if end < half {
                pixels[end as usize..(w - end) as usize].fill(sample(half));
            }
        }
        assets::bitmap(w, h, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::{Key, Shape};
    #[test]
    fn narrow_and_wide_search_rasters_match_the_analytical_profile() {
        for (width, height, scale) in [(17, 38, 1.), (145, 53, 1.25), (601, 63, 1.5), (721, 84, 2.)]
        {
            let key = Key {
                shape: Shape::Search,
                width,
                height,
                scale,
                dark: false,
                phase: 36,
            };
            let sprite = key.render().unwrap();
            let pixels = sprite.as_bytes(0).unwrap().as_chunks::<4>().0;
            for y in 0..height {
                for x in 0..width {
                    let depth = -key.distance((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
                    let vertical = 2. * (y as f32 + 0.5) / height as f32 - 1.;
                    let expected = crate::liquid::clear_glass(depth, vertical, scale, 1., false);
                    let alpha = (expected[3] * 255.).round() as u8;
                    assert!(pixels[(y * width + x) as usize][3].abs_diff(alpha) <= 1);
                }
            }
        }
    }

    #[test]
    fn search_surfaces_only_paint_the_optical_edge() {
        for dark in [false, true] {
            for shape in [Shape::Search, Shape::Compact, Shape::Dismiss] {
                for phase in [0, 18, 36] {
                    let key = Key {
                        shape,
                        width: if shape == Shape::Search { 178 } else { 40 },
                        height: 40,
                        scale: 1.,
                        dark,
                        phase,
                    };
                    let sprite = key.render().unwrap();
                    let bytes = sprite.as_bytes(0).unwrap();
                    let pixels = bytes.as_chunks::<4>().0;
                    let center = (key.height / 2 * key.width + key.width / 2) as usize;
                    assert_eq!(pixels[center], [0; 4]);
                    assert!(pixels.iter().any(|c| c[3] > 40));
                    assert!(pixels.iter().all(|c| c[0] == c[1] && c[1] == c[2]));
                }
            }
        }
    }

    #[test]
    fn search_has_a_round_cap_and_dismiss_expands_symmetrically() {
        for phase in 0..=36 {
            let key = Key {
                shape: Shape::Search,
                width: 168 - u32::from(phase),
                height: 42,
                scale: 1.,
                dark: false,
                phase,
            };
            for y in [0., 4., 10., 21.] {
                assert_eq!(key.distance(5., y), key.distance(key.width as f32 - 5., y));
            }
            let button = Key {
                shape: Shape::Dismiss,
                width: 38,
                height: 38,
                ..key
            };
            let radius = 16. + 2. * phase as f32 / 36.;
            assert_eq!(button.distance(19., 19.), -radius);
            assert_eq!(button.distance(1., 19.), button.distance(19., 37.));
            assert!(button.distance(0., 19.) >= 1.);
        }
    }
}
