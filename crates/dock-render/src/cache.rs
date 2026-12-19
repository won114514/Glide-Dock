//! Bounded frame raster, layout, backdrop, and shadow caches owned by `Renderer`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use dock_core::Color as ThemeColor;
use dock_core::geometry::Rect;
use dock_core::theme::Palette;
use tiny_skia::Pixmap;

use crate::shadow::CroppedShadow;
use crate::text_backend::{TextBackend, Weight};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MenuBackdropKey {
    pub width: u32,
    pub height: u32,
    pub scale_bits: u32,
    pub palette: Palette,
    pub separators: Vec<i32>,
}

pub(crate) struct MenuBackdropCache {
    pub key: MenuBackdropKey,
    pub pixmap: Arc<Pixmap>,
}

/// Identity of a cropped soft shadow: destination size plus every geometric and
/// color parameter. Static dock/tooltip shadows hit this across frames, avoiding
/// a 3-pass blur and several heap allocations per frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ShadowKey {
    width: u32,
    height: u32,
    rect: [u32; 4],
    radius_bits: u32,
    blur_bits: u32,
    offset_bits: u32,
    color: [u8; 4],
}

impl ShadowKey {
    pub(crate) fn new(
        width: u32,
        height: u32,
        rect: Rect,
        radius: f32,
        blur: f32,
        offset: f32,
        color: ThemeColor,
    ) -> Self {
        Self {
            width,
            height,
            rect: [
                rect.x.to_bits(),
                rect.y.to_bits(),
                rect.width.to_bits(),
                rect.height.to_bits(),
            ],
            radius_bits: radius.to_bits(),
            blur_bits: blur.to_bits(),
            offset_bits: offset.to_bits(),
            color: [color.r, color.g, color.b, color.a],
        }
    }
}

#[derive(Default)]
pub(crate) struct ShadowCache {
    entries: HashMap<ShadowKey, Arc<CroppedShadow>>,
    order: VecDeque<ShadowKey>,
}

impl ShadowCache {
    pub(crate) fn get_or_render(
        &mut self,
        key: ShadowKey,
        render: impl FnOnce() -> Option<CroppedShadow>,
    ) -> Option<Arc<CroppedShadow>> {
        if let Some(cached) = self.entries.get(&key).cloned() {
            if self.order.back() != Some(&key) {
                if let Some(pos) = self.order.iter().position(|k| k == &key) {
                    self.order.remove(pos);
                }
                self.order.push_back(key);
            }
            return Some(cached);
        }
        let shadow = Arc::new(render()?);
        // A handful of distinct shadows exist per frame (dock, tooltip, error);
        // bound the cache so animated geometry cannot grow it without limit.
        while self.order.len() >= 8
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, Arc::clone(&shadow));
        Some(shadow)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TextLayoutKey {
    text: String,
    max_width_bits: u32,
    size_bits: u32,
    weight: Weight,
}

#[derive(Default)]
pub(crate) struct TextLayoutCache {
    entries: HashMap<TextLayoutKey, (String, f32)>,
    order: VecDeque<TextLayoutKey>,
}

impl TextLayoutCache {
    pub(crate) fn get_or_measure(
        &mut self,
        backend: &dyn TextBackend,
        text: &str,
        max_width: f32,
        size: f32,
        weight: Weight,
    ) -> (String, f32) {
        let key = TextLayoutKey {
            text: text.to_owned(),
            max_width_bits: max_width.to_bits(),
            size_bits: size.to_bits(),
            weight,
        };
        if let Some(cached) = self.entries.get(&key) {
            return cached.clone();
        }
        let label = backend.ellipsize(text, max_width, size, weight);
        let width = backend.measure(&label, size, weight);
        if self.order.len() >= 64
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        let result = (label, width);
        self.entries.insert(key, result.clone());
        result
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

/// Maximum number of cached raster assets (text glyphs + placeholder tiles).
const MAX_RASTER_ENTRIES: usize = 48;
/// Maximum byte budget for cached raster assets (4 MiB RGBA).
const MAX_RASTER_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum RasterKey {
    Text {
        text: String,
        size: u32,
        color: [u8; 3],
        weight: Weight,
    },
    Placeholder {
        kind: u8,
        monogram: char,
        color_index: u8,
        size: u32,
        unresolved: bool,
    },
}

pub(crate) struct RasterCache {
    assets: HashMap<RasterKey, Arc<Pixmap>>,
    order: VecDeque<RasterKey>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for RasterCache {
    fn default() -> Self {
        Self {
            assets: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_entries: MAX_RASTER_ENTRIES,
            max_bytes: MAX_RASTER_BYTES,
        }
    }
}

impl RasterCache {
    pub(crate) fn get_or_render(
        &mut self,
        key: RasterKey,
        render: impl FnOnce() -> Option<Pixmap>,
    ) -> Option<Arc<Pixmap>> {
        if let Some(pixels) = self.assets.get(&key).cloned() {
            // Touch on hit so eviction is LRU, not FIFO.
            if self.order.back() != Some(&key) {
                if let Some(pos) = self.order.iter().position(|k| k == &key) {
                    self.order.remove(pos);
                }
                self.order.push_back(key);
            }
            return Some(pixels);
        }
        let pixels = Arc::new(render()?);
        let added_bytes = (pixels.width() as usize)
            .saturating_mul(pixels.height() as usize)
            .saturating_mul(4);
        while (self.order.len() >= self.max_entries
            || (!self.order.is_empty()
                && self.total_bytes.saturating_add(added_bytes) > self.max_bytes))
            && let Some(oldest) = self.order.pop_front()
        {
            if let Some(removed) = self.assets.remove(&oldest) {
                let bytes = (removed.width() as usize)
                    .saturating_mul(removed.height() as usize)
                    .saturating_mul(4);
                self.total_bytes = self.total_bytes.saturating_sub(bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(added_bytes);
        self.order.push_back(key.clone());
        self.assets.insert(key, Arc::clone(&pixels));
        Some(pixels)
    }

    pub(crate) fn clear(&mut self) {
        self.assets.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

#[derive(Default)]
pub(crate) struct RenderCaches {
    pub menu_backdrops: Vec<MenuBackdropCache>,
    pub raster: RasterCache,
    pub layout: TextLayoutCache,
    pub shadows: ShadowCache,
}

impl RenderCaches {
    pub(crate) fn trim(&mut self) {
        self.menu_backdrops.clear();
        self.raster.clear();
        self.layout.clear();
        self.shadows.clear();
    }

    pub(crate) fn clear_text(&mut self) {
        self.raster.clear();
        self.layout.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_cache_hit_matches_fresh_render() {
        let rect = Rect::new(10.0, 12.0, 120.0, 40.0);
        let color = ThemeColor::rgba(0, 0, 0, 130);
        let (w, h) = (220, 120);
        let fresh = crate::shadow::shadow_layer_cropped(w, h, rect, 8.0, 6.0, 2.0, color)
            .expect("fresh shadow");
        let key = ShadowKey::new(w, h, rect, 8.0, 6.0, 2.0, color);
        let mut cache = ShadowCache::default();
        let first = cache
            .get_or_render(key.clone(), || {
                crate::shadow::shadow_layer_cropped(w, h, rect, 8.0, 6.0, 2.0, color)
            })
            .expect("first render");
        assert_eq!(first.pixmap.data(), fresh.pixmap.data());
        assert_eq!((first.x, first.y), (fresh.x, fresh.y));
        // Second call must hit the cache (render closure must not run).
        let second = cache
            .get_or_render(key, || panic!("shadow cache miss on identical key"))
            .expect("cached hit");
        assert_eq!(second.pixmap.data(), fresh.pixmap.data());
    }

    #[test]
    fn shadow_key_distinguishes_geometry_and_color() {
        let rect = Rect::new(0.0, 0.0, 50.0, 20.0);
        let a = ShadowKey::new(100, 60, rect, 4.0, 3.0, 1.0, ThemeColor::rgba(0, 0, 0, 100));
        let b = ShadowKey::new(100, 60, rect, 4.0, 3.0, 1.0, ThemeColor::rgba(0, 0, 0, 101));
        let c = ShadowKey::new(100, 60, rect, 5.0, 3.0, 1.0, ThemeColor::rgba(0, 0, 0, 100));
        assert_ne!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn raster_cache_deduplicates_placeholders_and_bounds_bytes() {
        let mut cache = RasterCache::default();
        let key = RasterKey::Placeholder {
            kind: 0,
            monogram: 'A',
            color_index: 2,
            size: 64,
            unresolved: false,
        };
        let first = cache
            .get_or_render(key.clone(), || Pixmap::new(64, 64))
            .expect("first");
        let second = cache
            .get_or_render(key, || panic!("expected placeholder cache hit"))
            .expect("second");
        assert!(Arc::ptr_eq(&first, &second));

        // Force byte budget eviction with a tiny limit.
        let mut bounded = RasterCache {
            max_bytes: 16 * 16 * 4 * 2,
            ..RasterCache::default()
        };
        for i in 0..4u8 {
            let k = RasterKey::Placeholder {
                kind: 0,
                monogram: 'A',
                color_index: i,
                size: 16,
                unresolved: false,
            };
            let _ = bounded.get_or_render(k, || Pixmap::new(16, 16));
        }
        assert!(bounded.total_bytes <= 16 * 16 * 4 * 2);
        assert!(bounded.assets.len() <= 2);
    }
}
