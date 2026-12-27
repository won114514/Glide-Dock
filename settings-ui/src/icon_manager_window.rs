//! Standalone `IconManagerWindow` controller, 5-column pack picker overlay,
//! Rust-side filtering/search, in-memory thumbnail cache, and async thumbnail
//! decoder producing exact physical-pixel premultiplied RGBA for Slint `Image`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use dock_core::settings_ipc::{
    DockItemIconView, IconPackView, SettingsCommand, SettingsIconManageView,
};
use dock_core::{IconOrigin, ItemKind, LockRecover};
use dock_platform_windows::{
    ComGuard, animations_enabled, extract_icon_thumbnail, list_pack_icon_entries,
    pick_custom_icon_file, pick_folder, pick_icon_pack_zip,
};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, VecModel};
use windows::Win32::Foundation::HWND;

use crate::{
    DockItemIconRow, IconManagerWindow, IconPackCardItem, PackPickerEntry, PackPickerRow,
    SettingsWindow,
};

const PICKER_PAGE_SIZE: usize = 80;
const MAX_THUMB_CACHE_ENTRIES: usize = 512;
pub(crate) const PACK_PREVIEW_LOGICAL_PX: u32 = 24;
pub(crate) const DOCK_ITEM_LOGICAL_PX: u32 = 32;
pub(crate) const PICKER_CELL_LOGICAL_PX: u32 = 36;

pub(crate) fn thumb_size_for_scale(logical_px: u32, scale_factor: f32) -> u32 {
    let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    ((logical_px as f32) * sf).round().clamp(16.0, 256.0) as u32
}

pub(crate) fn thumb_size_for_window(window: &IconManagerWindow, logical_px: u32) -> u32 {
    thumb_size_for_scale(logical_px, window.window().scale_factor())
}

/// Bounded in-memory thumbnail cache avoiding redundant WIC/Shell decoding and
/// preventing visual flash when status/filter updates refresh list models.
#[derive(Default)]
pub(crate) struct IconThumbCache {
    entries: HashMap<(String, u32), Image>,
}

impl IconThumbCache {
    pub(crate) fn get(&self, path: &str, size: u32) -> Option<Image> {
        if path.trim().is_empty() {
            return None;
        }
        self.entries.get(&(path.to_string(), size)).cloned()
    }

    pub(crate) fn insert(&mut self, path: String, size: u32, image: Image) {
        if self.entries.len() >= MAX_THUMB_CACHE_ENTRIES {
            self.entries.clear();
        }
        self.entries.insert((path, size), image);
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Cached picker state for the inline "from active icon pack" modal overlay.
pub(crate) struct PackPickerState {
    pub(crate) target_item_id: u32,
    pub(crate) target_name: String,
    pub(crate) pack_id: String,
    pub(crate) all_entries: Vec<(String, PathBuf)>,
    pub(crate) query: String,
    pub(crate) limit: usize,
}

impl Default for PackPickerState {
    fn default() -> Self {
        Self {
            target_item_id: 0,
            target_name: String::new(),
            pack_id: String::new(),
            all_entries: Vec::new(),
            query: String::new(),
            limit: PICKER_PAGE_SIZE,
        }
    }
}

impl PackPickerState {
    pub(crate) fn close_keeping_cache(&mut self) {
        self.target_item_id = 0;
        self.target_name.clear();
        self.query.clear();
        self.limit = PICKER_PAGE_SIZE;
    }
}

/// Lookup table pairing `SettingsWindow`'s icon pack dropdown indices with pack IDs.
pub(crate) struct IconPackLists {
    ids: Vec<String>,
    labels: Vec<slint::SharedString>,
}

impl IconPackLists {
    pub(crate) fn from_packs(packs: &[IconPackView]) -> Self {
        let mut ids = Vec::with_capacity(packs.len() + 1);
        let mut labels = Vec::with_capacity(packs.len() + 1);
        ids.push(String::new());
        labels.push("程序默认图标".into());
        for pack in packs {
            ids.push(pack.id.clone());
            labels.push(pack.name.as_str().into());
        }
        Self { ids, labels }
    }

    pub(crate) fn model(&self) -> slint::ModelRc<slint::SharedString> {
        Rc::new(VecModel::from(self.labels.clone())).into()
    }

    pub(crate) fn index_for(&self, pack_id: &str) -> i32 {
        self.ids
            .iter()
            .position(|id| id.eq_ignore_ascii_case(pack_id))
            .unwrap_or(0) as i32
    }

    pub(crate) fn id_at(&self, index: i32) -> &str {
        self.ids
            .get(index.max(0) as usize)
            .map(String::as_str)
            .unwrap_or("")
    }

    pub(crate) fn same_entries(&self, other: &Self) -> bool {
        self.ids == other.ids && self.labels == other.labels
    }
}

/// Formats the compact summary shown on `外观 -> 图标与图标包管理器`.
pub(crate) fn icon_pack_summary(
    active_pack_id: &str,
    packs: &[IconPackView],
    items: &[DockItemIconView],
) -> String {
    let custom_count = items
        .iter()
        .filter(|i| matches!(i.origin, IconOrigin::CustomFile | IconOrigin::PackManual))
        .count();
    if !active_pack_id.is_empty()
        && let Some(pack) = packs
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(active_pack_id))
    {
        return format!(
            "{} · 匹配 {}/{}",
            pack.name, pack.matched_count, pack.total_matchable
        );
    }
    if custom_count > 0 {
        format!("默认图标 · {custom_count} 项自定义")
    } else if !packs.is_empty() {
        format!("已安装 {} 套图标包", packs.len())
    } else {
        "默认图标".to_string()
    }
}

pub(crate) fn apply_icon_picker_to_settings_window(
    window: &SettingsWindow,
    active_pack_id: &str,
    packs: &[IconPackView],
    items: &[DockItemIconView],
    lists: &IconPackLists,
) {
    window.set_icon_pack_labels(lists.model());
    let idx = lists.index_for(active_pack_id);
    if window.get_icon_pack_index() != idx {
        window.set_icon_pack_index(idx);
    }
    let summary = icon_pack_summary(active_pack_id, packs, items);
    if window.get_icon_pack_summary().as_str() != summary {
        window.set_icon_pack_summary(summary.into());
    }
    let unmatched = if active_pack_id.is_empty() {
        0
    } else {
        items.iter().filter(|i| i.unmatched).count() as i32
    };
    if window.get_icon_unmatched_count() != unmatched {
        window.set_icon_unmatched_count(unmatched);
    }
}

/// Stable target identity so async thumbnail completions never write to a stale
/// row index after filtering, searching, or pack refreshes.
pub(crate) enum ThumbTarget {
    PackPreview {
        pack_id: String,
        slot: usize,
        path: String,
        size: u32,
    },
    DockItem {
        item_id: u32,
        path: String,
        size: u32,
    },
    PickerCell {
        row_idx: usize,
        col: usize,
        rel_path: String,
        path: String,
        size: u32,
    },
}

impl ThumbTarget {
    fn path_and_size(&self) -> (&str, u32) {
        match self {
            Self::PackPreview { path, size, .. }
            | Self::DockItem { path, size, .. }
            | Self::PickerCell { path, size, .. } => (path.as_str(), *size),
        }
    }
}

struct ThumbRequest {
    generation: u64,
    target: ThumbTarget,
}

/// Asynchronous thumbnail decoder keeping `glide-settings.exe` responsive while
/// reading local image files, `.ico` containers, or Shell/UWP app icons.
pub(crate) struct IconThumbLoader {
    pack_gen: Arc<AtomicU64>,
    item_gen: Arc<AtomicU64>,
    picker_gen: Arc<AtomicU64>,
    tx: Sender<Vec<ThumbRequest>>,
}

impl Default for IconThumbLoader {
    fn default() -> Self {
        let pack_gen = Arc::new(AtomicU64::new(0));
        let item_gen = Arc::new(AtomicU64::new(0));
        let picker_gen = Arc::new(AtomicU64::new(0));
        let (tx, rx) = mpsc::channel::<Vec<ThumbRequest>>();

        let wg_pack = Arc::clone(&pack_gen);
        let wg_item = Arc::clone(&item_gen);
        let wg_picker = Arc::clone(&picker_gen);
        let _ = thread::Builder::new()
            .name("glide-settings-thumbs".to_string())
            .spawn(move || {
                let mut com: Option<ComGuard> = None;
                while let Ok(batch) = rx.recv() {
                    for req in batch {
                        let current = match req.target {
                            ThumbTarget::PackPreview { .. } => wg_pack.load(Ordering::Acquire),
                            ThumbTarget::DockItem { .. } => wg_item.load(Ordering::Acquire),
                            ThumbTarget::PickerCell { .. } => wg_picker.load(Ordering::Acquire),
                        };
                        let (path, size) = req.target.path_and_size();
                        if req.generation != current || path.trim().is_empty() {
                            continue;
                        }
                        let _ = com.get_or_insert_with(ComGuard::sta);
                        let Ok(image) = extract_icon_thumbnail(path, size) else {
                            continue;
                        };
                        if image.width == 0 || image.height == 0 {
                            continue;
                        }
                        let width = image.width;
                        let height = image.height;
                        let premultiplied = image.rgba;
                        let gen_copy = req.generation;
                        let target = req.target;
                        let _ = slint::invoke_from_event_loop(move || {
                            crate::apply_icon_thumbnail(
                                target,
                                gen_copy,
                                width,
                                height,
                                premultiplied,
                            );
                        });
                    }
                }
            });

        Self {
            pack_gen,
            item_gen,
            picker_gen,
            tx,
        }
    }
}

impl IconThumbLoader {
    pub(crate) fn current_pack_gen(&self) -> u64 {
        self.pack_gen.load(Ordering::Acquire)
    }

    pub(crate) fn current_item_gen(&self) -> u64 {
        self.item_gen.load(Ordering::Acquire)
    }

    pub(crate) fn current_picker_gen(&self) -> u64 {
        self.picker_gen.load(Ordering::Acquire)
    }

    pub(crate) fn cancel_all(&self) {
        self.pack_gen.fetch_add(1, Ordering::AcqRel);
        self.item_gen.fetch_add(1, Ordering::AcqRel);
        self.picker_gen.fetch_add(1, Ordering::AcqRel);
    }

    fn request_pack_previews(&self, uncached: Vec<(String, usize, String)>, size: u32) {
        let generation = self.pack_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if uncached.is_empty() {
            return;
        }
        let batch: Vec<ThumbRequest> = uncached
            .into_iter()
            .map(|(pack_id, slot, path)| ThumbRequest {
                generation,
                target: ThumbTarget::PackPreview {
                    pack_id,
                    slot,
                    path,
                    size,
                },
            })
            .collect();
        let _ = self.tx.send(batch);
    }

    fn request_item_icons(&self, uncached: Vec<(u32, String)>, size: u32) {
        let generation = self.item_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if uncached.is_empty() {
            return;
        }
        let batch: Vec<ThumbRequest> = uncached
            .into_iter()
            .map(|(item_id, path)| ThumbRequest {
                generation,
                target: ThumbTarget::DockItem {
                    item_id,
                    path,
                    size,
                },
            })
            .collect();
        let _ = self.tx.send(batch);
    }

    fn request_picker_cells(&self, uncached: Vec<(usize, usize, String, PathBuf)>, size: u32) {
        let generation = self.picker_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if uncached.is_empty() {
            return;
        }
        let batch: Vec<ThumbRequest> = uncached
            .into_iter()
            .map(|(row_idx, col, rel_path, path)| ThumbRequest {
                generation,
                target: ThumbTarget::PickerCell {
                    row_idx,
                    col,
                    rel_path,
                    path: path.to_string_lossy().into_owned(),
                    size,
                },
            })
            .collect();
        let _ = self.tx.send(batch);
    }
}

pub(crate) struct DecodedThumb {
    pub(crate) target: ThumbTarget,
    pub(crate) generation: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) premultiplied_rgba: Vec<u8>,
}

pub(crate) fn apply_decoded_thumbnail(
    window: &IconManagerWindow,
    cache: &mut IconThumbCache,
    loader: &IconThumbLoader,
    decoded: DecodedThumb,
) {
    let DecodedThumb {
        target,
        generation,
        width,
        height,
        premultiplied_rgba,
    } = decoded;
    let expected_len = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if premultiplied_rgba.len() != expected_len {
        return;
    }
    let valid_gen = match &target {
        ThumbTarget::PackPreview { .. } => generation == loader.current_pack_gen(),
        ThumbTarget::DockItem { .. } => generation == loader.current_item_gen(),
        ThumbTarget::PickerCell { .. } => generation == loader.current_picker_gen(),
    };
    if !valid_gen {
        return;
    }

    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&premultiplied_rgba, width, height);
    let image = Image::from_rgba8_premultiplied(buffer);
    let (cache_path, cache_size) = target.path_and_size();
    cache.insert(cache_path.to_string(), cache_size, image.clone());

    match target {
        ThumbTarget::PackPreview { pack_id, slot, .. } => {
            let model = window.get_packs();
            let Some(pack_idx) = (0..model.row_count()).find(|&idx| {
                model
                    .row_data(idx)
                    .is_some_and(|card| card.id.as_str() == pack_id)
            }) else {
                return;
            };
            if let Some(mut card) = model.row_data(pack_idx) {
                match slot {
                    0 => {
                        card.has_preview_0 = true;
                        card.preview_0 = image;
                    }
                    1 => {
                        card.has_preview_1 = true;
                        card.preview_1 = image;
                    }
                    2 => {
                        card.has_preview_2 = true;
                        card.preview_2 = image;
                    }
                    3 => {
                        card.has_preview_3 = true;
                        card.preview_3 = image;
                    }
                    _ => return,
                }
                model.set_row_data(pack_idx, card);
            }
        }
        ThumbTarget::DockItem { item_id, .. } => {
            let model = window.get_dock_items();
            let target_id = item_id as i32;
            let Some(row_idx) = (0..model.row_count())
                .find(|&idx| model.row_data(idx).is_some_and(|row| row.id == target_id))
            else {
                return;
            };
            if let Some(mut row) = model.row_data(row_idx) {
                row.has_icon = true;
                row.icon = image;
                model.set_row_data(row_idx, row);
            }
        }
        ThumbTarget::PickerCell {
            row_idx,
            col,
            rel_path,
            ..
        } => {
            let model = window.get_picker_rows();
            if let Some(mut row) = model.row_data(row_idx) {
                let entry = match col {
                    0 => &mut row.c0,
                    1 => &mut row.c1,
                    2 => &mut row.c2,
                    3 => &mut row.c3,
                    4 => &mut row.c4,
                    _ => return,
                };
                if entry.rel_path.as_str() != rel_path {
                    return;
                }
                entry.has_icon = true;
                entry.icon = image;
                model.set_row_data(row_idx, row);
            }
        }
    }
}

pub(crate) struct IconManagerWindowInit<'a> {
    pub(crate) dock_hwnd: isize,
    pub(crate) commands: &'a Sender<SettingsCommand>,
    pub(crate) font_family: &'a str,
    pub(crate) theme_id: &'a str,
    pub(crate) accent_id: &'a str,
    pub(crate) system_dark: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) respect_reduced_motion: bool,
    pub(crate) picker: &'a Arc<Mutex<PackPickerState>>,
}

pub(crate) fn create_icon_manager_window(
    init: &IconManagerWindowInit<'_>,
) -> Result<IconManagerWindow, slint::PlatformError> {
    let window = IconManagerWindow::new()?;
    let area = crate::appearance::WindowArea::for_dock(init.dock_hwnd);
    window.set_available_width(area.width);
    window.set_available_height(area.height);
    window.set_theme(init.theme_id.into());
    window.set_accent(init.accent_id.into());
    window.set_system_dark(init.system_dark);
    window.set_system_animations(animations_enabled());
    window.set_motion_enabled(init.motion_enabled);
    window.set_respect_reduced_motion(init.respect_reduced_motion);
    window.set_font_family(init.font_family.into());
    window.set_dwm_rounded(crate::settings_window::dwm_rounded_supported());
    {
        let weak = window.as_weak();
        crate::settings_window::install_window_chrome_hook_with_scale_callback(
            window.window(),
            move || {
                weak.upgrade().is_some_and(|w| {
                    crate::settings_window::is_dark_mode(
                        crate::settings_window::theme_mode_from_id(w.get_theme().as_str()),
                        w.get_system_dark(),
                    )
                })
            },
            || false,
            || {
                let _ = slint::invoke_from_event_loop(crate::on_icon_manager_scale_factor_changed);
            },
        );
    }

    window.window().on_close_requested(|| {
        crate::on_icon_manager_closed();
        slint::CloseRequestResponse::HideWindow
    });

    let weak = window.as_weak();
    window.on_close_requested(move || {
        if let Some(window) = weak.upgrade() {
            let _ = window.hide();
        }
        crate::on_icon_manager_closed();
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_import_zip(move || {
        let owner = weak.upgrade().map(|w| native_hwnd(&w)).unwrap_or_default();
        match pick_icon_pack_zip(owner, None) {
            Ok(Some(path)) => {
                let _ = actions.send(SettingsCommand::ImportIconPackZip(
                    path.to_string_lossy().into_owned(),
                ));
            }
            Ok(None) => {}
            Err(error) => {
                if let Some(window) = weak.upgrade() {
                    show_icon_toast(&window, error, false);
                }
            }
        }
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_import_folder(move || {
        let owner = weak.upgrade().map(|w| native_hwnd(&w)).unwrap_or_default();
        match pick_folder(owner, "导入图标包文件夹", None) {
            Ok(Some(path)) => {
                let _ = actions.send(SettingsCommand::ImportIconPackFolder(
                    path.to_string_lossy().into_owned(),
                ));
            }
            Ok(None) => {}
            Err(error) => {
                if let Some(window) = weak.upgrade() {
                    show_icon_toast(&window, error, false);
                }
            }
        }
    });

    let actions = init.commands.clone();
    window.on_open_icons_dir(move || {
        let _ = actions.send(SettingsCommand::OpenIconsDirectory);
    });

    let actions = init.commands.clone();
    window.on_refresh_packs(move || {
        let _ = actions.send(SettingsCommand::RefreshIconPacks);
    });

    window.on_apply_pack(move |id| {
        crate::on_icon_pack_apply(id.as_str());
    });

    let actions = init.commands.clone();
    window.on_delete_pack(move |id| {
        let _ = actions.send(SettingsCommand::DeleteIconPack(id.to_string()));
    });

    window.on_item_filter_changed(move |filter| {
        crate::on_icon_item_filter_changed(filter);
    });

    window.on_item_query_changed(move |query| {
        crate::on_icon_item_query_changed(query.as_str());
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    window.on_pick_custom_icon(move |item_id| {
        let owner = weak.upgrade().map(|w| native_hwnd(&w)).unwrap_or_default();
        match pick_custom_icon_file(owner, None) {
            Ok(Some(path)) => {
                let _ = actions.send(SettingsCommand::SetItemCustomIcon {
                    item_id: item_id as u32,
                    source_path: path.to_string_lossy().into_owned(),
                });
            }
            Ok(None) => {}
            Err(error) => {
                if let Some(window) = weak.upgrade() {
                    show_icon_toast(&window, error, false);
                }
            }
        }
    });

    window.on_open_pack_picker(move |item_id| {
        crate::on_icon_open_pack_picker(item_id as u32);
    });

    let actions = init.commands.clone();
    window.on_reset_item_icon(move |item_id| {
        let _ = actions.send(SettingsCommand::ResetItemIcon(item_id as u32));
    });

    let actions = init.commands.clone();
    window.on_reset_all_custom_icons(move || {
        let _ = actions.send(SettingsCommand::ResetAllCustomIcons);
    });

    let weak = window.as_weak();
    let picker = Arc::clone(init.picker);
    window.on_picker_close(move || {
        if let Some(window) = weak.upgrade() {
            window.set_picker_open(false);
        }
        picker.lock_recover().close_keeping_cache();
    });

    window.on_picker_query_changed(move |query| {
        crate::on_icon_picker_query_changed(query.as_str());
    });

    window.on_picker_load_more(move || {
        crate::on_icon_picker_load_more();
    });

    let weak = window.as_weak();
    let actions = init.commands.clone();
    let picker = Arc::clone(init.picker);
    window.on_picker_select(move |rel_path| {
        let (item_id, pack_id) = {
            let mut guard = picker.lock_recover();
            let pair = (guard.target_item_id, guard.pack_id.clone());
            guard.close_keeping_cache();
            pair
        };
        if item_id != 0 && !pack_id.is_empty() {
            let _ = actions.send(SettingsCommand::SetItemPackIcon {
                item_id,
                pack_id,
                rel_path: rel_path.to_string(),
            });
        }
        if let Some(window) = weak.upgrade() {
            window.set_picker_open(false);
        }
    });

    Ok(window)
}

pub(crate) fn show_icon_manager_window(
    window: &IconManagerWindow,
    dock_hwnd: isize,
    theme_id: &str,
    system_dark: bool,
) -> bool {
    let area = crate::appearance::WindowArea::for_dock(dock_hwnd);
    window.set_available_width(area.width);
    window.set_available_height(area.height);
    window.set_system_animations(animations_enabled());
    window.set_theme(theme_id.into());
    window.set_system_dark(system_dark);
    crate::appearance::show_auxiliary(window, &area, 860.0, 650.0, theme_id, system_dark)
}

pub(crate) fn show_icon_toast(
    window: &IconManagerWindow,
    msg: impl Into<slint::SharedString>,
    success: bool,
) {
    window.set_error_toast(msg.into());
    window.set_toast_tone(if success { "success" } else { "error" }.into());
}

pub(crate) fn apply_icon_manage_status(
    window: &IconManagerWindow,
    packs: &[IconPackView],
    view: &SettingsIconManageView,
) {
    if window.get_busy() != view.busy {
        window.set_busy(view.busy);
    }
    if window.get_status().as_str() != view.status {
        window.set_status(view.status.as_str().into());
    }
    if window.get_active_pack_id().as_str() != view.active_pack_id {
        window.set_active_pack_id(view.active_pack_id.as_str().into());
    }
    let (active_name, active_matched) = if !view.active_pack_id.is_empty() {
        packs
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(&view.active_pack_id))
            .map(|p| (p.name.as_str(), p.matched_count as i32))
            .unwrap_or((view.active_pack_id.as_str(), 0))
    } else {
        ("", 0)
    };
    if window.get_active_pack_name().as_str() != active_name {
        window.set_active_pack_name(active_name.into());
    }
    if window.get_active_pack_matched_count() != active_matched {
        window.set_active_pack_matched_count(active_matched);
    }
}

pub(crate) fn apply_icon_packs_list(
    window: &IconManagerWindow,
    packs: &[IconPackView],
    cache: &IconThumbCache,
    loader: &IconThumbLoader,
) {
    let thumb_size = thumb_size_for_window(window, PACK_PREVIEW_LOGICAL_PX);
    let mut uncached = Vec::new();
    let cards: Vec<IconPackCardItem> = packs
        .iter()
        .map(|pack| {
            let mut meta_parts = Vec::new();
            if !pack.author.trim().is_empty() {
                meta_parts.push(pack.author.trim().to_string());
            }
            if !pack.license.trim().is_empty() {
                meta_parts.push(pack.license.trim().to_string());
            }
            let matched_ratio = if pack.total_matchable == 0 {
                0.0
            } else {
                (pack.matched_count as f32 / pack.total_matchable as f32).clamp(0.0, 1.0)
            };

            let mut slot_img = |slot: usize| -> (bool, Image) {
                let Some(path) = pack.preview_paths.get(slot) else {
                    return (false, Image::default());
                };
                if path.trim().is_empty() {
                    return (false, Image::default());
                }
                if let Some(cached) = cache.get(path, thumb_size) {
                    (true, cached)
                } else {
                    uncached.push((pack.id.clone(), slot, path.clone()));
                    (false, Image::default())
                }
            };
            let (has_preview_0, preview_0) = slot_img(0);
            let (has_preview_1, preview_1) = slot_img(1);
            let (has_preview_2, preview_2) = slot_img(2);
            let (has_preview_3, preview_3) = slot_img(3);

            IconPackCardItem {
                id: pack.id.as_str().into(),
                name: pack.name.as_str().into(),
                meta: meta_parts.join(" · ").into(),
                description: pack.description.as_str().into(),
                count_text: format!("{} 个图标", pack.icon_count).into(),
                match_text: format!("匹配 {}/{} 项", pack.matched_count, pack.total_matchable)
                    .into(),
                matched_ratio,
                active: pack.active,
                has_preview_0,
                preview_0,
                has_preview_1,
                preview_1,
                has_preview_2,
                preview_2,
                has_preview_3,
                preview_3,
            }
        })
        .collect();
    window.set_packs(Rc::new(VecModel::from(cards)).into());
    loader.request_pack_previews(uncached, thumb_size);
}

pub(crate) fn filter_dock_items<'a>(
    items: &'a [DockItemIconView],
    filter: i32,
    query: &str,
) -> Vec<&'a DockItemIconView> {
    let q = query.trim().to_lowercase();
    items
        .iter()
        .filter(|item| {
            let matches_filter = match filter {
                1 => item.unmatched,
                2 => matches!(item.origin, IconOrigin::CustomFile | IconOrigin::PackManual),
                _ => true,
            };
            if !matches_filter {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            item.display_name.to_lowercase().contains(&q)
                || item.target_summary.to_lowercase().contains(&q)
        })
        .collect()
}

pub(crate) fn apply_dock_items_list(
    window: &IconManagerWindow,
    items: &[DockItemIconView],
    cache: &IconThumbCache,
    loader: &IconThumbLoader,
) {
    let total_count = items.len() as i32;
    let unmatched_count = items.iter().filter(|i| i.unmatched).count() as i32;
    let custom_count = items
        .iter()
        .filter(|i| matches!(i.origin, IconOrigin::CustomFile | IconOrigin::PackManual))
        .count() as i32;
    if window.get_total_item_count() != total_count {
        window.set_total_item_count(total_count);
    }
    if window.get_unmatched_count() != unmatched_count {
        window.set_unmatched_count(unmatched_count);
    }
    if window.get_custom_count() != custom_count {
        window.set_custom_count(custom_count);
    }

    refresh_filtered_dock_items(
        window,
        items,
        window.get_item_filter(),
        window.get_item_query().as_str(),
        cache,
        loader,
    );
}

pub(crate) fn refresh_filtered_dock_items(
    window: &IconManagerWindow,
    items: &[DockItemIconView],
    filter: i32,
    query: &str,
    cache: &IconThumbCache,
    loader: &IconThumbLoader,
) {
    let thumb_size = thumb_size_for_window(window, DOCK_ITEM_LOGICAL_PX);
    let filtered = filter_dock_items(items, filter, query);
    let mut uncached = Vec::new();
    let rows: Vec<DockItemIconRow> = filtered
        .into_iter()
        .map(|item| {
            let has_custom = matches!(item.origin, IconOrigin::CustomFile | IconOrigin::PackManual);
            let (badge_text, badge_tone) = match item.origin {
                IconOrigin::CustomFile => ("单独自定义", "neutral"),
                IconOrigin::PackManual => ("图标包自选", "neutral"),
                IconOrigin::PackAuto => ("图标包匹配", "good"),
                IconOrigin::Default if item.unmatched => ("未匹配", "warn"),
                IconOrigin::Default => ("程序默认", "neutral"),
            };
            let (has_icon, icon) = if item.resolved_icon_path.trim().is_empty() {
                (false, Image::default())
            } else if let Some(cached) = cache.get(&item.resolved_icon_path, thumb_size) {
                (true, cached)
            } else {
                uncached.push((item.id, item.resolved_icon_path.clone()));
                (false, Image::default())
            };
            DockItemIconRow {
                id: item.id as i32,
                name: item.display_name.as_str().into(),
                subtitle: item.target_summary.as_str().into(),
                badge_text: badge_text.into(),
                badge_tone: badge_tone.into(),
                unmatched: item.unmatched,
                has_custom,
                is_widget: item.kind == ItemKind::Widget,
                has_icon,
                icon,
            }
        })
        .collect();
    window.set_dock_items(Rc::new(VecModel::from(rows)).into());
    loader.request_item_icons(uncached, thumb_size);
}

pub(crate) fn apply_icon_manager_data(
    window: &IconManagerWindow,
    packs: &[IconPackView],
    items: &[DockItemIconView],
    view: &SettingsIconManageView,
    cache: &IconThumbCache,
    loader: &IconThumbLoader,
) {
    apply_icon_manage_status(window, packs, view);
    apply_icon_packs_list(window, packs, cache, loader);
    apply_dock_items_list(window, items, cache, loader);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_picker_for_item(
    window: &IconManagerWindow,
    picker: &Arc<Mutex<PackPickerState>>,
    cache: &IconThumbCache,
    loader: &IconThumbLoader,
    icons_dir: &str,
    pack_id: &str,
    item_id: u32,
    item_name: String,
) {
    let need_scan = {
        let guard = picker.lock_recover();
        guard.pack_id != pack_id || guard.all_entries.is_empty()
    };
    let entries_opt = need_scan.then(|| {
        let packs_dir = PathBuf::from(icons_dir).join("packs");
        list_pack_icon_entries(&packs_dir, pack_id)
    });
    {
        let mut guard = picker.lock_recover();
        if let Some(entries) = entries_opt {
            guard.pack_id = pack_id.to_string();
            guard.all_entries = entries;
        }
        guard.target_item_id = item_id;
        guard.target_name = item_name.clone();
        guard.query.clear();
        guard.limit = PICKER_PAGE_SIZE;
    }
    window.set_picker_target_name(item_name.into());
    window.set_picker_query("".into());
    refresh_picker_rows(window, picker, cache, loader);
    window.set_picker_open(true);
}

pub(crate) fn refresh_picker_rows(
    window: &IconManagerWindow,
    picker: &Arc<Mutex<PackPickerState>>,
    cache: &IconThumbCache,
    loader: &IconThumbLoader,
) {
    let thumb_size = thumb_size_for_window(window, PICKER_CELL_LOGICAL_PX);
    let (filtered, limit): (Vec<(String, PathBuf)>, usize) = {
        let guard = picker.lock_recover();
        let q = guard.query.trim().to_lowercase();
        let matched = guard
            .all_entries
            .iter()
            .filter(|(rel, _)| q.is_empty() || rel.to_lowercase().contains(&q))
            .cloned()
            .collect();
        (matched, guard.limit)
    };
    let total = filtered.len();
    let visible_count = total.min(limit);
    let mut rows = Vec::with_capacity(visible_count.div_ceil(5));
    let mut uncached = Vec::new();

    for (row_idx, chunk) in filtered[..visible_count].chunks(5).enumerate() {
        let mut make_entry = |col: usize| -> (bool, PackPickerEntry) {
            if let Some((rel, abs)) = chunk.get(col) {
                let path_str = abs.to_string_lossy();
                let (has_icon, icon) = if let Some(cached) = cache.get(&path_str, thumb_size) {
                    (true, cached)
                } else {
                    uncached.push((row_idx, col, rel.clone(), abs.clone()));
                    (false, Image::default())
                };
                let label = rel
                    .rsplit('/')
                    .next()
                    .unwrap_or(rel)
                    .rsplit_once('.')
                    .map(|(s, _)| s)
                    .unwrap_or(rel);
                (
                    true,
                    PackPickerEntry {
                        rel_path: rel.as_str().into(),
                        label: label.into(),
                        has_icon,
                        icon,
                    },
                )
            } else {
                (false, PackPickerEntry::default())
            }
        };
        let (has_0, c0) = make_entry(0);
        let (has_1, c1) = make_entry(1);
        let (has_2, c2) = make_entry(2);
        let (has_3, c3) = make_entry(3);
        let (has_4, c4) = make_entry(4);
        rows.push(PackPickerRow {
            has_0,
            c0,
            has_1,
            c1,
            has_2,
            c2,
            has_3,
            c3,
            has_4,
            c4,
        });
    }

    window.set_picker_shown_count(visible_count as i32);
    window.set_picker_total_count(total as i32);
    window.set_picker_has_more(total > visible_count);
    window.set_picker_rows(Rc::new(VecModel::from(rows)).into());
    loader.request_picker_cells(uncached, thumb_size);
}

fn native_hwnd(window: &IconManagerWindow) -> HWND {
    let mut hwnd = HWND::default();
    window.window().with_winit_window(|native| {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = native.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            hwnd = HWND(win32.hwnd.get() as *mut _);
        }
    });
    hwnd
}
