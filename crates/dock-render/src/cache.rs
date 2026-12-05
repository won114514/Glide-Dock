//! Bounded frame raster, layout, backdrop, and shadow caches owned by `Renderer`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use dock_core::theme::Palette;
use tiny_skia::Pixmap;

use crate::shadow::CroppedShadow;
use crate::text::Weight;
use crate::text_backend::TextBackend;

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
    pub pixmap: Pixmap,
}

pub(crate) struct ShadowCache {
    pub key: ShadowKey,
    pub shadow: CroppedShadow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShadowKey {
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub rect_width: u32,
    pub rect_height: u32,
    pub radius: u32,
    pub blur: u32,
    pub offset: i32,
    pub color: u32,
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
}

#[derive(Default)]
pub(crate) struct RasterCache {
    assets: HashMap<RasterKey, Arc<Pixmap>>,
    order: VecDeque<RasterKey>,
}

impl RasterCache {
    pub(crate) fn get_or_render(
        &mut self,
        key: RasterKey,
        render: impl FnOnce() -> Option<Pixmap>,
    ) -> Option<Arc<Pixmap>> {
        if let Some(pixels) = self.assets.get(&key) {
            return Some(Arc::clone(pixels));
        }
        let pixels = Arc::new(render()?);
        if self.order.len() >= 32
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

#[derive(Default)]
pub(crate) struct RenderCaches {
    pub shadow: Option<ShadowCache>,
    pub menu_backdrops: Vec<MenuBackdropCache>,
    pub raster: RasterCache,
    pub layout: TextLayoutCache,
}

impl RenderCaches {
    pub(crate) fn trim(&mut self) {
        self.shadow = None;
        self.menu_backdrops.clear();
        self.raster.clear();
        self.layout.clear();
    }

    pub(crate) fn clear_text(&mut self) {
        self.raster.clear();
        self.layout.clear();
    }
}
