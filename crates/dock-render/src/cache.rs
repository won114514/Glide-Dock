//! Bounded frame raster, layout, backdrop, and shadow caches owned by `Renderer`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use dock_core::Color as ThemeColor;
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

/// Identity of a position- and alpha-independent soft shadow mask. Moving or
/// fading shadows (drag, tooltip, error bubble) reuse the same blurred mask
/// and apply translation + opacity at blit time.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ShadowKey {
    shape_w_bits: u32,
    shape_h_bits: u32,
    radius_bits: u32,
    blur_bits: u32,
    color_rgb: [u8; 3],
}

impl ShadowKey {
    pub(crate) fn new(
        shape_w: f32,
        shape_h: f32,
        radius: f32,
        blur: f32,
        color: ThemeColor,
    ) -> Self {
        Self {
            shape_w_bits: shape_w.to_bits(),
            shape_h_bits: shape_h.to_bits(),
            radius_bits: radius.to_bits(),
            blur_bits: blur.to_bits(),
            color_rgb: [color.r, color.g, color.b],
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

struct TextLayoutEntry {
    max_width_bits: u32,
    size_bits: u32,
    weight: Weight,
    label: Arc<str>,
    width: f32,
    last_used: u64,
}

#[derive(Default)]
pub(crate) struct TextLayoutCache {
    entries: HashMap<Box<str>, Vec<TextLayoutEntry>>,
    count: usize,
    tick: u64,
}

impl TextLayoutCache {
    pub(crate) fn measure(
        &mut self,
        backend: &dyn TextBackend,
        text: &str,
        size: f32,
        weight: Weight,
    ) -> f32 {
        let size_bits = size.to_bits();
        let inf_bits = f32::INFINITY.to_bits();
        if let Some(bucket) = self.entries.get_mut(text)
            && let Some(entry) = bucket.iter_mut().find(|entry| {
                entry.size_bits == size_bits
                    && entry.weight == weight
                    && (entry.max_width_bits == inf_bits || entry.label.as_ref() == text)
            })
        {
            self.tick = self.tick.wrapping_add(1);
            entry.last_used = self.tick;
            return entry.width;
        }
        let width = backend.measure(text, size, weight);
        if self.count >= 64 {
            self.evict_lru();
        }
        self.tick = self.tick.wrapping_add(1);
        let entry = TextLayoutEntry {
            max_width_bits: inf_bits,
            size_bits,
            weight,
            label: Arc::from(text),
            width,
            last_used: self.tick,
        };
        if let Some(bucket) = self.entries.get_mut(text) {
            bucket.push(entry);
        } else {
            self.entries.insert(Box::from(text), vec![entry]);
        }
        self.count += 1;
        width
    }

    pub(crate) fn get_or_measure(
        &mut self,
        backend: &dyn TextBackend,
        text: &str,
        max_width: f32,
        size: f32,
        weight: Weight,
    ) -> (Arc<str>, f32) {
        let max_width_bits = max_width.to_bits();
        let size_bits = size.to_bits();
        let inf_bits = f32::INFINITY.to_bits();
        if let Some(bucket) = self.entries.get_mut(text)
            && let Some(entry) = bucket.iter_mut().find(|entry| {
                entry.size_bits == size_bits
                    && entry.weight == weight
                    && (entry.max_width_bits == max_width_bits
                        || (entry.max_width_bits == inf_bits && entry.width <= max_width))
            })
        {
            self.tick = self.tick.wrapping_add(1);
            entry.last_used = self.tick;
            return (Arc::clone(&entry.label), entry.width);
        }
        let (label_string, width) = backend.ellipsize_with_width(text, max_width, size, weight);
        let label: Arc<str> = Arc::from(label_string);
        if self.count >= 64 {
            self.evict_lru();
        }
        self.tick = self.tick.wrapping_add(1);
        let entry = TextLayoutEntry {
            max_width_bits,
            size_bits,
            weight,
            label: Arc::clone(&label),
            width,
            last_used: self.tick,
        };
        if let Some(bucket) = self.entries.get_mut(text) {
            bucket.push(entry);
        } else {
            self.entries.insert(Box::from(text), vec![entry]);
        }
        self.count += 1;
        (label, width)
    }

    fn evict_lru(&mut self) {
        let mut oldest: Option<(Box<str>, usize, u64)> = None;
        for (key, bucket) in &self.entries {
            for (index, entry) in bucket.iter().enumerate() {
                if oldest
                    .as_ref()
                    .is_none_or(|(_, _, tick)| entry.last_used < *tick)
                {
                    oldest = Some((key.clone(), index, entry.last_used));
                }
            }
        }
        if let Some((key, index, _)) = oldest
            && let Some(bucket) = self.entries.get_mut(&key)
        {
            bucket.swap_remove(index);
            if bucket.is_empty() {
                self.entries.remove(&key);
            }
            self.count = self.count.saturating_sub(1);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.count = 0;
        self.tick = 0;
    }
}

/// Maximum number of cached raster assets (text glyphs + placeholder tiles).
const MAX_RASTER_ENTRIES: usize = 48;
/// Maximum byte budget for cached raster assets (4 MiB RGBA).
const MAX_RASTER_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PlaceholderKey {
    pub kind: u8,
    pub monogram: char,
    pub color_index: u8,
    pub size: u32,
    pub unresolved: bool,
}

struct TextRasterEntry {
    size: u32,
    color: [u8; 3],
    weight: Weight,
    pixmap: Arc<Pixmap>,
    bytes: usize,
    last_used: u64,
}

struct PlaceholderRasterEntry {
    pixmap: Arc<Pixmap>,
    bytes: usize,
    last_used: u64,
}

pub(crate) struct RasterCache {
    text_assets: HashMap<Box<str>, Vec<TextRasterEntry>>,
    placeholders: HashMap<PlaceholderKey, PlaceholderRasterEntry>,
    count: usize,
    tick: u64,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for RasterCache {
    fn default() -> Self {
        Self {
            text_assets: HashMap::new(),
            placeholders: HashMap::new(),
            count: 0,
            tick: 0,
            total_bytes: 0,
            max_entries: MAX_RASTER_ENTRIES,
            max_bytes: MAX_RASTER_BYTES,
        }
    }
}

fn pixmap_bytes(pixels: &Pixmap) -> usize {
    (pixels.width() as usize)
        .saturating_mul(pixels.height() as usize)
        .saturating_mul(4)
}

impl RasterCache {
    pub(crate) fn get_or_render_text(
        &mut self,
        text: &str,
        size: u32,
        color: [u8; 3],
        weight: Weight,
        render: impl FnOnce() -> Option<Pixmap>,
    ) -> Option<Arc<Pixmap>> {
        if let Some(bucket) = self.text_assets.get_mut(text)
            && let Some(entry) = bucket
                .iter_mut()
                .find(|entry| entry.size == size && entry.color == color && entry.weight == weight)
        {
            self.tick = self.tick.wrapping_add(1);
            entry.last_used = self.tick;
            return Some(Arc::clone(&entry.pixmap));
        }
        let pixels = Arc::new(render()?);
        let added_bytes = pixmap_bytes(&pixels);
        self.evict_for(added_bytes);
        self.tick = self.tick.wrapping_add(1);
        let entry = TextRasterEntry {
            size,
            color,
            weight,
            pixmap: Arc::clone(&pixels),
            bytes: added_bytes,
            last_used: self.tick,
        };
        if let Some(bucket) = self.text_assets.get_mut(text) {
            bucket.push(entry);
        } else {
            self.text_assets.insert(Box::from(text), vec![entry]);
        }
        self.count += 1;
        self.total_bytes = self.total_bytes.saturating_add(added_bytes);
        Some(pixels)
    }

    pub(crate) fn get_or_render_placeholder(
        &mut self,
        key: PlaceholderKey,
        render: impl FnOnce() -> Option<Pixmap>,
    ) -> Option<Arc<Pixmap>> {
        if let Some(entry) = self.placeholders.get_mut(&key) {
            self.tick = self.tick.wrapping_add(1);
            entry.last_used = self.tick;
            return Some(Arc::clone(&entry.pixmap));
        }
        let pixels = Arc::new(render()?);
        let added_bytes = pixmap_bytes(&pixels);
        self.evict_for(added_bytes);
        self.tick = self.tick.wrapping_add(1);
        self.placeholders.insert(
            key,
            PlaceholderRasterEntry {
                pixmap: Arc::clone(&pixels),
                bytes: added_bytes,
                last_used: self.tick,
            },
        );
        self.count += 1;
        self.total_bytes = self.total_bytes.saturating_add(added_bytes);
        Some(pixels)
    }

    fn evict_for(&mut self, added_bytes: usize) {
        while self.count >= self.max_entries
            || (self.count > 0 && self.total_bytes.saturating_add(added_bytes) > self.max_bytes)
        {
            enum Victim {
                Text(Box<str>, usize),
                Placeholder(PlaceholderKey),
            }
            let mut oldest: Option<(u64, Victim)> = None;
            for (key, bucket) in &self.text_assets {
                for (index, entry) in bucket.iter().enumerate() {
                    if oldest
                        .as_ref()
                        .is_none_or(|(tick, _)| entry.last_used < *tick)
                    {
                        oldest = Some((entry.last_used, Victim::Text(key.clone(), index)));
                    }
                }
            }
            for (&key, entry) in &self.placeholders {
                if oldest
                    .as_ref()
                    .is_none_or(|(tick, _)| entry.last_used < *tick)
                {
                    oldest = Some((entry.last_used, Victim::Placeholder(key)));
                }
            }
            let Some((_, victim)) = oldest else {
                break;
            };
            match victim {
                Victim::Text(key, index) => {
                    if let Some(bucket) = self.text_assets.get_mut(&key) {
                        let removed = bucket.swap_remove(index);
                        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                        if bucket.is_empty() {
                            self.text_assets.remove(&key);
                        }
                        self.count = self.count.saturating_sub(1);
                    }
                }
                Victim::Placeholder(key) => {
                    if let Some(removed) = self.placeholders.remove(&key) {
                        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                        self.count = self.count.saturating_sub(1);
                    }
                }
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.text_assets.clear();
        self.placeholders.clear();
        self.count = 0;
        self.tick = 0;
        self.total_bytes = 0;
    }
}

const MAX_ICON_RASTER_ENTRIES: usize = 128;
const MAX_ICON_RASTER_BYTES: usize = 6 * 1024 * 1024;

struct IconRasterEntry {
    source: Weak<Pixmap>,
    raster: Arc<Pixmap>,
    bytes: usize,
    last_used: u64,
}

/// Bounded LRU cache of resting/downscaled CPU icon rasters keyed by source
/// pointer identity and target integer pixel size.
#[derive(Default)]
pub(crate) struct IconRasterCache {
    entries: HashMap<(usize, u32, u32), IconRasterEntry>,
    total_bytes: usize,
    tick: u64,
}

impl IconRasterCache {
    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn get_or_render(
        &mut self,
        source: &Arc<Pixmap>,
        dst_w: u32,
        dst_h: u32,
        render: impl FnOnce() -> Option<Pixmap>,
    ) -> Option<Arc<Pixmap>> {
        self.tick = self.tick.wrapping_add(1);
        let key = (Arc::as_ptr(source) as usize, dst_w, dst_h);
        // Each entry holds a Weak, keeping its source allocation reserved
        // until eviction. A live Arc at that address is the same source.
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = self.tick;
            return Some(Arc::clone(&entry.raster));
        }
        let raster = Arc::new(render()?);
        let bytes = pixmap_bytes(&raster);
        if bytes > MAX_ICON_RASTER_BYTES {
            return Some(raster);
        }
        self.prune_dead();
        while self.entries.len() >= MAX_ICON_RASTER_ENTRIES
            || self.total_bytes.saturating_add(bytes) > MAX_ICON_RASTER_BYTES
        {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(&k, _)| k)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.entries.insert(
            key,
            IconRasterEntry {
                source: Arc::downgrade(source),
                raster: Arc::clone(&raster),
                bytes,
                last_used: self.tick,
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        Some(raster)
    }

    fn prune_dead(&mut self) {
        let mut bytes = self.total_bytes;
        self.entries.retain(|_, entry| {
            let alive = entry.source.strong_count() != 0;
            if !alive {
                bytes = bytes.saturating_sub(entry.bytes);
            }
            alive
        });
        self.total_bytes = bytes;
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
        self.tick = 0;
    }
}

#[derive(Default)]
pub(crate) struct RenderCaches {
    pub menu_backdrops: Vec<MenuBackdropCache>,
    pub raster: RasterCache,
    pub layout: TextLayoutCache,
    pub shadows: ShadowCache,
    pub glint: Option<crate::glint::GlintCache>,
    pub icon_rasters: IconRasterCache,
}

impl RenderCaches {
    pub(crate) fn trim(&mut self) {
        self.menu_backdrops.clear();
        self.raster.clear();
        self.layout.clear();
        self.shadows.clear();
        self.icon_rasters.clear();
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
    fn icon_raster_hits_only_for_the_same_live_source() {
        let mut cache = IconRasterCache::default();
        let mut source = Arc::new(Pixmap::new(4, 4).unwrap());
        let first = cache
            .get_or_render(&source, 2, 2, || Pixmap::new(2, 2))
            .unwrap();
        let hit = cache
            .get_or_render(&source, 2, 2, || panic!("unexpected miss"))
            .unwrap();
        assert!(Arc::ptr_eq(&first, &hit));

        // Changing the only strong reference detaches it from the cached Weak.
        Arc::make_mut(&mut source).fill(tiny_skia::Color::WHITE);
        let new = cache
            .get_or_render(&source, 2, 2, || Pixmap::new(2, 2))
            .unwrap();
        assert!(!Arc::ptr_eq(&new, &first));
        assert_eq!(cache.entry_count(), 1);
        assert_eq!(cache.total_bytes, 2 * 2 * 4);
    }

    #[test]
    fn shadow_cache_reuses_mask_across_positions_and_alphas() {
        let color_a = ThemeColor::rgba(0, 0, 0, 130);
        let color_b = ThemeColor::rgba(0, 0, 0, 220);
        let key_a = ShadowKey::new(120.0, 40.0, 8.0, 6.0, color_a);
        let key_b = ShadowKey::new(120.0, 40.0, 8.0, 6.0, color_b);
        assert_eq!(key_a, key_b);
        let fresh =
            crate::shadow::shadow_mask_cropped(120.0, 40.0, 8.0, 6.0, [0, 0, 0]).expect("mask");
        let mut cache = ShadowCache::default();
        let first = cache
            .get_or_render(key_a, || {
                crate::shadow::shadow_mask_cropped(120.0, 40.0, 8.0, 6.0, [0, 0, 0])
            })
            .expect("first render");
        assert_eq!(first.pixmap.data(), fresh.pixmap.data());
        assert_eq!((first.x, first.y), (fresh.x, fresh.y));
        // Second call with a different alpha must hit the cache (closure must not run).
        let second = cache
            .get_or_render(key_b, || panic!("shadow cache miss on alpha change"))
            .expect("cached hit");
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn shadow_key_distinguishes_size_radius_and_rgb() {
        let a = ShadowKey::new(50.0, 20.0, 4.0, 3.0, ThemeColor::rgba(0, 0, 0, 100));
        let b = ShadowKey::new(50.0, 20.0, 4.0, 3.0, ThemeColor::rgba(1, 0, 0, 100));
        let c = ShadowKey::new(50.0, 20.0, 5.0, 3.0, ThemeColor::rgba(0, 0, 0, 100));
        let d = ShadowKey::new(52.0, 20.0, 4.0, 3.0, ThemeColor::rgba(0, 0, 0, 100));
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }

    #[test]
    fn raster_cache_deduplicates_placeholders_and_bounds_bytes() {
        let mut cache = RasterCache::default();
        let key = PlaceholderKey {
            kind: 0,
            monogram: 'A',
            color_index: 2,
            size: 64,
            unresolved: false,
        };
        let first = cache
            .get_or_render_placeholder(key, || Pixmap::new(64, 64))
            .expect("first");
        let second = cache
            .get_or_render_placeholder(key, || panic!("expected placeholder cache hit"))
            .expect("second");
        assert!(Arc::ptr_eq(&first, &second));

        // Force byte budget eviction with a tiny limit.
        let mut bounded = RasterCache {
            max_bytes: 16 * 16 * 4 * 2,
            ..RasterCache::default()
        };
        for i in 0..4u8 {
            let k = PlaceholderKey {
                kind: 0,
                monogram: 'A',
                color_index: i,
                size: 16,
                unresolved: false,
            };
            let _ = bounded.get_or_render_placeholder(k, || Pixmap::new(16, 16));
        }
        assert!(bounded.total_bytes <= 16 * 16 * 4 * 2);
        assert!(bounded.count <= 2);
    }
}
