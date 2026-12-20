//! Icon providers and generated placeholder tiles.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Weak};

use dock_core::Color as ThemeColor;
use dock_core::Rect;
use dock_core::models::{DockItem, ItemKind};
use tiny_skia::{Color, Pixmap};

use crate::painter;
use crate::text_backend::{TextBackend, Weight};

/// Supplies application icons to the renderer.
///
/// The platform layer extracts icons on a worker thread; the app inserts the
/// results into [`IconMap`]. Tests and previews can use the same map directly.
pub trait IconSource {
    /// Returns the best available icon for `item`.
    fn icon(&self, item: &DockItem) -> Option<Arc<Pixmap>>;
}

/// An icon source that never returns icons (placeholder tiles are drawn).
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NoIcons;

#[cfg(test)]
impl IconSource for NoIcons {
    fn icon(&self, _item: &DockItem) -> Option<Arc<Pixmap>> {
        None
    }
}

/// Default byte budget for cached icon bitmaps (16 MiB of unique RGBA pixels).
const DEFAULT_ICON_MAP_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling when growing the byte budget dynamically for large docks.
const MAX_ICON_MAP_BYTES: usize = 32 * 1024 * 1024;

struct IconEntry {
    pixmap: Arc<Pixmap>,
    requested_size: u32,
    last_used: Cell<u64>,
}

// Count only owners inside the map. Frames, previews and other users may
// keep an Arc alive long after the last cache entry has been evicted.
#[derive(Default)]
struct PixelUsage {
    refs: HashMap<usize, usize>,
    bytes: usize,
}

impl PixelUsage {
    fn add(&mut self, pixmap: &Arc<Pixmap>) {
        let refs = self.refs.entry(Arc::as_ptr(pixmap) as usize).or_default();
        if *refs == 0 {
            self.bytes += pixmap_bytes(pixmap);
        }
        *refs += 1;
    }

    fn remove(&mut self, pixmap: &Arc<Pixmap>) {
        let key = Arc::as_ptr(pixmap) as usize;
        let refs = self
            .refs
            .get_mut(&key)
            .expect("cached pixmap is accounted for");
        *refs -= 1;
        if *refs == 0 {
            self.refs.remove(&key);
            self.bytes -= pixmap_bytes(pixmap);
        }
    }
}

/// An in-memory icon map with dual count + unique-byte budgets, true LRU
/// eviction, and source-key `Arc<Pixmap>` deduplication.
pub struct IconMap {
    icons: HashMap<u32, IconEntry>,
    source_pool: HashMap<(String, u32, u32), Weak<Pixmap>>,
    usage: PixelUsage,
    tick: Cell<u64>,
    capacity: usize,
    max_bytes: usize,
}

impl Default for IconMap {
    fn default() -> Self {
        Self {
            icons: HashMap::new(),
            source_pool: HashMap::new(),
            usage: PixelUsage::default(),
            tick: Cell::new(0),
            capacity: 64,
            max_bytes: DEFAULT_ICON_MAP_MAX_BYTES,
        }
    }
}

impl IconMap {
    /// Creates an empty map with the default capacity and byte budget.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the maximum number of retained icons (minimum 1) and evicts LRU
    /// entries beyond the count or unique-byte budget.
    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(1);
        let needed_bytes = self
            .capacity
            .saturating_mul(160 * 160 * 4)
            .min(MAX_ICON_MAP_BYTES);
        self.max_bytes = DEFAULT_ICON_MAP_MAX_BYTES.max(needed_bytes);
        self.evict_over_budget(None);
    }

    /// Overrides the unique-byte budget (minimum 1 byte) and evicts LRU entries.
    pub fn set_byte_budget(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1);
        self.evict_over_budget(None);
    }

    /// Inserts an icon for an item id without source-key deduplication.
    pub fn insert(&mut self, item_id: u32, pixmap: Pixmap) {
        self.insert_shared(item_id, None, pixmap);
    }

    /// Inserts an icon, sharing an existing `Arc<Pixmap>` when another live
    /// item already cached matching source, dimensions, and pixel data.
    pub fn insert_shared(&mut self, item_id: u32, source_key: Option<&str>, pixmap: Pixmap) {
        self.insert_requested(
            item_id,
            source_key,
            pixmap.width().max(pixmap.height()),
            pixmap,
        );
    }

    /// Stores the requested bucket separately because Shell can return a
    /// smaller bitmap than requested, even on a successful cache hit.
    pub fn insert_requested(
        &mut self,
        item_id: u32,
        source_key: Option<&str>,
        requested_size: u32,
        pixmap: Pixmap,
    ) {
        let width = pixmap.width();
        let height = pixmap.height();
        let shared = if let Some(key) = source_key.filter(|k| !k.is_empty()) {
            let pool_key = (key.to_ascii_lowercase(), width, height);
            // A shell source (for example the Recycle Bin) can change its
            // image without changing either the key or the requested size.
            if let Some(existing) = self.source_pool.get(&pool_key).and_then(Weak::upgrade)
                && existing.data() == pixmap.data()
            {
                existing
            } else {
                let arc = Arc::new(pixmap);
                self.source_pool.insert(pool_key, Arc::downgrade(&arc));
                arc
            }
        } else {
            Arc::new(pixmap)
        };
        let next = self.tick.get().wrapping_add(1);
        self.tick.set(next);
        self.usage.add(&shared);
        if let Some(old) = self.icons.insert(
            item_id,
            IconEntry {
                pixmap: shared,
                requested_size,
                last_used: Cell::new(next),
            },
        ) {
            self.usage.remove(&old.pixmap);
        }
        self.evict_over_budget(Some(item_id));
        if self.source_pool.len() > self.icons.len().saturating_mul(2).max(16) {
            self.source_pool.retain(|_, weak| weak.strong_count() != 0);
        }
    }

    /// Removes an icon.
    pub fn remove(&mut self, item_id: u32) -> Option<Arc<Pixmap>> {
        let removed = self.icons.remove(&item_id)?.pixmap;
        self.usage.remove(&removed);
        if self.source_pool.len() > self.icons.len().saturating_mul(2).max(16) {
            self.source_pool.retain(|_, weak| weak.strong_count() != 0);
        }
        Some(removed)
    }

    /// Retains only entries whose id is present in `keep`.
    pub fn trim_to_ids(&mut self, keep: &BTreeSet<u32>) {
        self.icons.retain(|id, entry| {
            let retain = keep.contains(id);
            if !retain {
                self.usage.remove(&entry.pixmap);
            }
            retain
        });
        self.source_pool.retain(|_, weak| weak.strong_count() != 0);
    }

    /// Drops every cached icon and releases pooled weak references.
    pub fn clear(&mut self) {
        self.icons = HashMap::new();
        self.source_pool = HashMap::new();
        self.usage = PixelUsage::default();
    }

    /// Returns total unique RGBA bytes held across cached icons (deduplicating shared `Arc`s).
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.usage.bytes
    }

    /// Whether an icon has already been loaded for this request size.
    #[must_use]
    pub fn has_size(&self, item_id: u32, requested_size: u32) -> bool {
        self.icons
            .get(&item_id)
            .is_some_and(|entry| entry.requested_size == requested_size)
    }

    fn evict_over_budget(&mut self, protect: Option<u32>) {
        while self.icons.len() > self.capacity
            || (self.icons.len() > 1 && self.byte_size() > self.max_bytes)
        {
            let oldest = self
                .icons
                .iter()
                .filter(|&(&id, _)| Some(id) != protect)
                .min_by_key(|(_, entry)| entry.last_used.get())
                .map(|(&id, _)| id);
            let Some(oldest) = oldest else {
                break;
            };
            self.remove(oldest);
        }
    }

    /// Number of cached icons.
    #[must_use]
    pub fn len(&self) -> usize {
        self.icons.len()
    }

    /// Returns `true` when no icons are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.icons.is_empty()
    }

    /// Returns `true` when an icon exists for the id.
    #[must_use]
    pub fn contains(&self, item_id: u32) -> bool {
        self.icons.contains_key(&item_id)
    }
}

fn pixmap_bytes(pixmap: &Pixmap) -> usize {
    (pixmap.width() as usize)
        .saturating_mul(pixmap.height() as usize)
        .saturating_mul(4)
}

impl IconSource for IconMap {
    fn icon(&self, item: &DockItem) -> Option<Arc<Pixmap>> {
        let entry = self.icons.get(&item.id)?;
        let next = self.tick.get().wrapping_add(1);
        self.tick.set(next);
        entry.last_used.set(next);
        Some(Arc::clone(&entry.pixmap))
    }
}

/// RGB color used by generated icon gradients.
type Rgb = (u8, u8, u8);
/// Top and bottom colors of a generated icon gradient.
type GradientPair = (Rgb, Rgb);

/// Palette of pleasant gradient pairs for generated icons.
const PLACEHOLDER_GRADIENTS: [GradientPair; 8] = [
    ((86, 130, 255), (46, 74, 190)),
    ((150, 108, 250), (88, 56, 190)),
    ((30, 190, 178), (14, 120, 112)),
    ((250, 146, 60), (196, 84, 26)),
    ((60, 200, 120), (24, 132, 74)),
    ((244, 96, 108), (176, 44, 58)),
    ((40, 190, 220), (16, 122, 156)),
    ((236, 92, 160), (178, 32, 108)),
];

/// Draws a generated placeholder tile for an item without a real icon.
pub fn draw_placeholder(
    pixmap: &mut Pixmap,
    item: &DockItem,
    rect: Rect,
    fonts: &dyn TextBackend,
    unresolved: bool,
) {
    if rect.width <= 1.0 || rect.height <= 1.0 {
        return;
    }
    let (top, bottom) = placeholder_colors(item);
    let radius = rect.width * 0.23;
    painter::fill_rounded_vertical(
        pixmap,
        rect,
        radius,
        Color::from_rgba8(top.0, top.1, top.2, 255),
        Color::from_rgba8(bottom.0, bottom.1, bottom.2, 255),
    );

    // Glassy highlight across the top third.
    let gloss = Rect::new(
        rect.x + rect.width * 0.06,
        rect.y + rect.height * 0.04,
        rect.width * 0.88,
        rect.height * 0.48,
    );
    painter::fill_rounded_vertical(
        pixmap,
        gloss,
        radius * 0.85,
        Color::from_rgba8(255, 255, 255, 38),
        Color::from_rgba8(255, 255, 255, 0),
    );

    painter::stroke_rounded(
        pixmap,
        rect.inset(0.5),
        radius,
        1.0,
        Color::from_rgba8(255, 255, 255, 26),
    );

    let glyph_color = Color::from_rgba8(255, 255, 255, 236);
    match item.kind {
        ItemKind::Folder => draw_folder_glyph(pixmap, rect, glyph_color),
        ItemKind::File => draw_file_glyph(pixmap, rect, glyph_color),
        ItemKind::Separator => {
            painter::filled_circle(
                pixmap,
                (rect.center().x, rect.center().y),
                rect.width * 0.08,
                glyph_color,
            );
        }
        ItemKind::Application | ItemKind::Widget => {
            let label = item.label();
            let character = label
                .chars()
                .find(|character| !character.is_whitespace())
                .unwrap_or('?');
            let letter = character.to_uppercase().to_string();
            let size = rect.width * 0.42;
            fonts.draw_line_centered(
                pixmap,
                &letter,
                rect.center().x,
                rect.center().y + rect.height * 0.01,
                size,
                ThemeColor::rgba(255, 255, 255, 240),
                Weight::Semibold,
            );
        }
    }

    if unresolved {
        painter::fill_rounded(pixmap, rect, radius, Color::from_rgba8(10, 10, 14, 80));
        draw_unresolved_badge(pixmap, rect);
    }
}

fn placeholder_colors(item: &DockItem) -> GradientPair {
    PLACEHOLDER_GRADIENTS[placeholder_color_index(item) as usize]
}

pub(crate) fn placeholder_color_index(item: &DockItem) -> u8 {
    let key = if item.target_path.is_empty() {
        item.display_name.as_str()
    } else {
        item.target_path.as_str()
    };
    let mut hash = 2_166_136_261u32;
    for byte in key.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    ((hash as usize) % PLACEHOLDER_GRADIENTS.len()) as u8
}

pub(crate) fn placeholder_monogram(item: &DockItem) -> char {
    match item.kind {
        ItemKind::Application | ItemKind::Widget => item
            .label()
            .chars()
            .find(|character| !character.is_whitespace())
            .and_then(|c| c.to_uppercase().next())
            .unwrap_or('?'),
        _ => '\0',
    }
}

fn draw_folder_glyph(pixmap: &mut Pixmap, rect: Rect, glyph_color: Color) {
    let body = Rect::new(
        rect.x + rect.width * 0.2,
        rect.y + rect.height * 0.36,
        rect.width * 0.6,
        rect.height * 0.4,
    );
    painter::fill_rounded(pixmap, body, rect.width * 0.055, glyph_color);
    let tab = Rect::new(
        rect.x + rect.width * 0.2,
        rect.y + rect.height * 0.28,
        rect.width * 0.28,
        rect.height * 0.14,
    );
    painter::fill_rounded(pixmap, tab, rect.width * 0.04, glyph_color);
}

fn draw_file_glyph(pixmap: &mut Pixmap, rect: Rect, glyph_color: Color) {
    let left = rect.x + rect.width * 0.29;
    let right = rect.x + rect.width * 0.71;
    let top = rect.y + rect.height * 0.24;
    let bottom = rect.y + rect.height * 0.76;
    let fold = rect.width * 0.14;
    let points = [
        (left, top),
        (right - fold, top),
        (right, top + fold),
        (right, bottom),
        (left, bottom),
    ];
    painter::filled_polygon(pixmap, &points, glyph_color);
    painter::filled_polygon(
        pixmap,
        &[
            (right - fold, top),
            (right - fold, top + fold),
            (right, top + fold),
        ],
        Color::from_rgba8(255, 255, 255, 110),
    );
}

pub(crate) fn draw_unresolved_badge(pixmap: &mut Pixmap, rect: Rect) {
    let radius = rect.width * 0.11;
    let center = (
        rect.right() - rect.width * 0.16,
        rect.y + rect.height * 0.16,
    );
    painter::filled_circle(
        pixmap,
        center,
        radius + 1.2,
        Color::from_rgba8(20, 20, 24, 190),
    );
    painter::filled_circle(pixmap, center, radius, Color::from_rgba8(245, 166, 35, 255));
    let bar_top = center.1 - radius * 0.52;
    let bar_bottom = center.1 + radius * 0.12;
    painter::line(
        pixmap,
        (center.0, bar_top),
        (center.0, bar_bottom),
        radius * 0.3,
        Color::from_rgba8(38, 28, 10, 240),
    );
    painter::filled_circle(
        pixmap,
        (center.0, center.1 + radius * 0.48),
        radius * 0.16,
        Color::from_rgba8(38, 28, 10, 240),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::DockItem;

    #[test]
    fn placeholder_is_deterministic() {
        let item = DockItem::application(1, "Editor", "C:\\Apps\\editor.exe");
        let first = placeholder_colors(&item);
        let second = placeholder_colors(&item);
        assert_eq!(first, second);
    }

    #[test]
    fn icon_map_evicts_oldest_beyond_capacity() {
        let mut map = IconMap::new();
        map.set_capacity(2);
        map.insert(1, Pixmap::new(4, 4).expect("pixmap"));
        map.insert(2, Pixmap::new(4, 4).expect("pixmap"));
        map.insert(3, Pixmap::new(4, 4).expect("pixmap"));
        assert!(!map.contains(1));
        assert!(map.contains(2));
        assert!(map.contains(3));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn icon_map_remove_keeps_order_consistent() {
        let mut map = IconMap::new();
        map.set_capacity(2);
        map.insert(1, Pixmap::new(4, 4).expect("pixmap"));
        map.insert(2, Pixmap::new(4, 4).expect("pixmap"));
        assert!(map.remove(1).is_some());
        map.insert(3, Pixmap::new(4, 4).expect("pixmap"));
        assert!(map.contains(2));
        assert!(map.contains(3));
    }

    #[test]
    fn placeholder_draws_pixels() {
        let item = DockItem::application(1, "Editor", "C:\\Apps\\editor.exe");
        let mut pixmap = Pixmap::new(64, 64).expect("pixmap");
        let fonts = crate::text_backend::NoText;
        draw_placeholder(
            &mut pixmap,
            &item,
            Rect::new(0.0, 0.0, 64.0, 64.0),
            &fonts,
            false,
        );
        assert!(pixmap.pixels().iter().any(|pixel| pixel.alpha() > 200));
    }

    #[test]
    fn changed_pixels_replace_live_source_even_at_the_same_size() {
        let mut cache = IconMap::new();
        let item = DockItem::application(1, "Bin", "shell:RecycleBinFolder");
        let put = |cache: &mut IconMap, red| {
            let mut bitmap = Pixmap::new(8, 8).unwrap();
            bitmap.fill(Color::from_rgba8(red, 0, 0, 255));
            cache.insert_shared(1, Some(&item.target_path), bitmap);
        };
        put(&mut cache, 37);
        let old = cache.icon(&item).unwrap();
        put(&mut cache, 211);
        let fresh = cache.icon(&item).unwrap();
        assert_eq!(fresh.data()[0], 211);
        assert!(!Arc::ptr_eq(&old, &fresh));
        put(&mut cache, 211);
        assert!(Arc::ptr_eq(&fresh, &cache.icon(&item).unwrap()));
    }

    #[test]
    fn requested_bucket_and_bytes_survive_sharing_replacement_and_eviction() {
        let mut map = IconMap::new();
        let item = DockItem::application(1, "One", "a");
        for id in [1, 2] {
            map.insert_requested(id, Some("a"), 96, Pixmap::new(16, 16).unwrap());
        }
        let outside = map.icon(&item).unwrap();
        assert!(map.has_size(1, 96));
        assert!(!map.has_size(1, 16));
        assert_eq!(map.byte_size(), 1024);
        map.insert_requested(1, Some("b"), 128, Pixmap::new(8, 8).unwrap());
        assert_eq!(map.byte_size(), 1280);
        map.remove(2);
        assert_eq!(map.byte_size(), 256);
        map.insert_requested(2, Some("a"), 96, Pixmap::new(16, 16).unwrap());
        assert!(Arc::ptr_eq(&outside, &map.icons[&2].pixmap));
        assert_eq!(map.byte_size(), 1280);
        map.set_capacity(1);
        assert_eq!(map.byte_size(), 1024);
        map.trim_to_ids(&BTreeSet::new());
        assert_eq!(map.byte_size(), 0);
        assert!(map.usage.refs.is_empty());
    }

    #[test]
    fn icon_map_respects_lru_touch_byte_budget_and_arc_sharing() {
        let mut map = IconMap::new();
        map.set_capacity(2);
        let item1 = DockItem::application(1, "One", "C:\\one.exe");
        map.insert(1, Pixmap::new(4, 4).expect("pixmap"));
        map.insert(2, Pixmap::new(4, 4).expect("pixmap"));
        // Touch item 1 so item 2 becomes the least recently used.
        assert!(map.icon(&item1).is_some());
        map.insert(3, Pixmap::new(4, 4).expect("pixmap"));
        assert!(map.contains(1));
        assert!(!map.contains(2));
        assert!(map.contains(3));

        // Shared source key reuses the same Arc and counts unique bytes once.
        let mut shared = IconMap::new();
        shared.set_capacity(10);
        shared.set_byte_budget(4 * 4 * 4 * 2);
        shared.insert_shared(1, Some("C:\\same.exe"), Pixmap::new(4, 4).expect("p"));
        shared.insert_shared(2, Some("c:\\SAME.exe"), Pixmap::new(4, 4).expect("p"));
        assert_eq!(shared.byte_size(), 4 * 4 * 4);
        let a = shared.icon(&DockItem::application(1, "A", "a")).expect("a");
        let b = shared.icon(&DockItem::application(2, "B", "b")).expect("b");
        assert!(Arc::ptr_eq(&a, &b));

        // Adding distinct icons beyond byte budget evicts LRU.
        shared.insert_shared(3, Some("C:\\other.exe"), Pixmap::new(4, 4).expect("p"));
        shared.insert_shared(4, Some("C:\\third.exe"), Pixmap::new(4, 4).expect("p"));
        assert!(shared.byte_size() <= 4 * 4 * 4 * 2);

        shared.trim_to_ids(&BTreeSet::from([4]));
        assert_eq!(shared.len(), 1);
        assert!(shared.contains(4));
        shared.clear();
        assert!(shared.is_empty());
        assert_eq!(shared.byte_size(), 0);
    }
}
