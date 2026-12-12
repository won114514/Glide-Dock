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
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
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

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum RasterKey {
    Text {
        text: String,
        size: u32,
        color: [u8; 3],
        weight: Weight,
    },
    Placeholder {
        id: u32,
        kind: u8,
        label: String,
        path: String,
        unresolved: bool,
    },
    Glass {
        width: u32,
        height: u32,
        radius: u32,
        theme: u8,
        opacity: u32,
        scale: u32,
    },
}

pub(crate) struct RasterCache {
    assets: HashMap<RasterKey, Arc<Pixmap>>,
    order: VecDeque<RasterKey>,
    capacity: usize,
}

impl Default for RasterCache {
    fn default() -> Self {
        Self {
            assets: HashMap::new(),
            order: VecDeque::new(),
            capacity: 32,
        }
    }
}

impl RasterCache {
    /// Sizes the cache so a dock with many entries does not evict its own working
    /// set within a single frame (placeholders are all live during icon load).
    pub(crate) fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(32);
    }

    pub(crate) fn get_or_render(
        &mut self,
        key: RasterKey,
        render: impl FnOnce() -> Option<Pixmap>,
    ) -> Option<Arc<Pixmap>> {
        if let Some(pixels) = self.assets.get(&key).cloned() {
            // Touch on hit so eviction is LRU, not FIFO.
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
            return Some(pixels);
        }
        let pixels = Arc::new(render()?);
        while self.order.len() >= self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.assets.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.assets.insert(key, Arc::clone(&pixels));
        Some(pixels)
    }

    pub(crate) fn clear(&mut self) {
        self.assets.clear();
        self.order.clear();
    }
}

/// Single-entry memo for the refracted backdrop.
///
/// One entry is enough: only the current capsule is live, and an LRU would keep
/// stale captures of a backdrop that changes every frame.
pub(crate) struct GlassMemo {
    pub(crate) key: u64,
    pub(crate) pixels: Arc<Pixmap>,
}

#[derive(Default)]
pub(crate) struct RenderCaches {
    pub menu_backdrops: Vec<MenuBackdropCache>,
    pub raster: RasterCache,
    pub layout: TextLayoutCache,
    pub shadows: ShadowCache,
    pub glass: Option<GlassMemo>,
}

impl RenderCaches {
    pub(crate) fn trim(&mut self) {
        self.menu_backdrops.clear();
        self.raster.clear();
        self.layout.clear();
        self.shadows.clear();
        self.glass = None;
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
}
