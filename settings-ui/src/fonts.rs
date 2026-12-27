//! Font catalog lists, on-demand fontique registration, and live Slint font switching.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use dock_core::LockRecover;
use dock_core::fonts::{
    FOLLOW_ZH_FONT_ID, FontCatalogEntry, SYSTEM_FONT_ID, format_byte_size, normalize_en_font_id,
    normalize_font_id,
};
use dock_core::settings_ipc::SettingsFontManageView;
use dock_platform_windows::fonts::{find_font_by_id, resolve_font_files};
use slint::{ComponentHandle, Model};

use crate::{FontCatalogItem, FontManagerWindow, NoticeDialog, SettingsWindow};

pub(crate) struct FontCatalogLists {
    zh_ids: Vec<String>,
    pub(crate) zh_labels: Vec<slint::SharedString>,
    en_ids: Vec<String>,
    en_labels: Vec<slint::SharedString>,
}

impl FontCatalogLists {
    pub(crate) fn from_catalog(catalog: &[FontCatalogEntry]) -> Self {
        let mut zh_ids = vec![SYSTEM_FONT_ID.to_string()];
        let mut zh_labels = vec!["系统默认（Segoe UI / 微软雅黑）".into()];
        let mut en_ids = vec![FOLLOW_ZH_FONT_ID.to_string(), SYSTEM_FONT_ID.to_string()];
        let mut en_labels = vec![
            "跟随中文字体（与上方中文保持一致）".into(),
            "系统默认（Segoe UI）".into(),
        ];

        for entry in catalog {
            if !entry.installed {
                continue;
            }
            if entry.language.supports_chinese() {
                zh_ids.push(entry.id.clone());
                zh_labels.push(entry.picker_label().into());
            }
            if entry.language.supports_english() {
                en_ids.push(entry.id.clone());
                en_labels.push(entry.picker_label().into());
            }
        }

        Self {
            zh_ids,
            zh_labels,
            en_ids,
            en_labels,
        }
    }

    pub(crate) fn same_entries(&self, other: &Self) -> bool {
        self.zh_ids == other.zh_ids
            && self.zh_labels == other.zh_labels
            && self.en_ids == other.en_ids
            && self.en_labels == other.en_labels
    }

    fn zh_model(&self) -> slint::ModelRc<slint::SharedString> {
        Rc::new(slint::VecModel::from(self.zh_labels.clone())).into()
    }

    fn en_model(&self) -> slint::ModelRc<slint::SharedString> {
        Rc::new(slint::VecModel::from(self.en_labels.clone())).into()
    }

    pub(crate) fn zh_index(&self, id: &str) -> i32 {
        self.zh_ids
            .iter()
            .position(|candidate| candidate == id)
            .unwrap_or(0) as i32
    }

    pub(crate) fn en_index(&self, id: &str) -> i32 {
        self.en_ids
            .iter()
            .position(|candidate| candidate == id)
            .unwrap_or(0) as i32
    }

    pub(crate) fn zh_id_at(&self, index: i32) -> &str {
        self.zh_ids
            .get(index.max(0) as usize)
            .map(String::as_str)
            .unwrap_or(SYSTEM_FONT_ID)
    }

    pub(crate) fn en_id_at(&self, index: i32) -> &str {
        self.en_ids
            .get(index.max(0) as usize)
            .map(String::as_str)
            .unwrap_or(FOLLOW_ZH_FONT_ID)
    }
}

pub(crate) fn installed_fonts_summary(catalog: &[FontCatalogEntry]) -> String {
    let installed_count = catalog.iter().filter(|entry| entry.installed).count();
    if installed_count == 0 {
        "未安装扩展字体".to_string()
    } else {
        format!("已安装 {installed_count} 套")
    }
}

pub(crate) struct ResolvedFontPair {
    pub(crate) zh_id: String,
    pub(crate) en_id: String,
    pub(crate) primary_family: String,
    pub(crate) fallback_changed: bool,
}

pub(crate) struct FontManager {
    inner: Mutex<FontManagerState>,
}

/// Refuse to read absurdly large font files into memory inside the settings UI.
const MAX_FONT_FILE_BYTES: u64 = 64 * 1024 * 1024;

struct RegisteredFontInfo {
    family_id: slint::fontique_012::fontique::FamilyId,
    family_name: String,
    // The catalog keeps file names and package metadata. Check local stamps
    // as well, since a reinstall can replace a file at the same path.
    stamps: Vec<(std::path::PathBuf, std::time::SystemTime)>,
}

struct FontManagerState {
    catalog: Arc<[FontCatalogEntry]>,
    collection: Option<slint::fontique_012::fontique::Collection>,
    default_hani_fallbacks: Vec<slint::fontique_012::fontique::FamilyId>,
    registered: HashMap<String, RegisteredFontInfo>,
    registered_paths: HashSet<String>,
    registrations_reset: bool,
    active_fallback_family: Option<slint::fontique_012::fontique::FamilyId>,
}

type Stamp = (std::path::PathBuf, std::time::SystemTime);
struct PreparedFile {
    path: std::path::PathBuf,
    modified: Option<std::time::SystemTime>,
    bytes: Vec<u8>,
}
type PreparedFiles = HashMap<String, Vec<PreparedFile>>;

fn stamps_changed(stamps: &[Stamp]) -> bool {
    stamps.iter().any(|(path, modified)| {
        std::fs::metadata(path).and_then(|m| m.modified()).ok() != Some(*modified)
    })
}

struct FontJob {
    version: u64,
    zh: String,
    en: String,
    catalog: Arc<[FontCatalogEntry]>,
    stamps: Vec<Stamp>,
    registered: HashSet<String>,
}

impl FontJob {
    fn read(&self, reset: bool) -> PreparedFiles {
        let mut prepared = PreparedFiles::new();
        for id in [&self.zh, &self.en] {
            if prepared.contains_key(id) || !reset && self.registered.contains(id) {
                continue;
            }
            let Some(entry) = find_font_by_id(&self.catalog, id).filter(|e| e.installed) else {
                continue;
            };
            let files = resolve_font_files(entry)
                .into_iter()
                .filter_map(|path| {
                    use std::io::Read;
                    let file = std::fs::File::open(&path).ok()?;
                    let meta = file.metadata().ok()?;
                    if meta.len() == 0 || meta.len() > MAX_FONT_FILE_BYTES {
                        return None;
                    }
                    let mut bytes = Vec::with_capacity(meta.len() as usize);
                    file.take(MAX_FONT_FILE_BYTES + 1)
                        .read_to_end(&mut bytes)
                        .ok()?;
                    if bytes.len() as u64 != meta.len() {
                        return None;
                    }
                    Some(PreparedFile {
                        path,
                        modified: meta.modified().ok(),
                        bytes,
                    })
                })
                .collect();
            prepared.insert(id.clone(), files);
        }
        prepared
    }
}

#[derive(Default)]
pub(crate) struct FontLoader {
    version: u64,
    next: Arc<Mutex<Option<FontJob>>>,
    wake: Option<std::sync::mpsc::SyncSender<()>>,
}

impl FontLoader {
    pub(crate) fn request(&mut self, manager: &FontManager, zh: &str, en: &str) {
        self.version = self.version.wrapping_add(1);
        let job = manager.make_job(self.version, zh, en);
        if self.wake.is_none() {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let next = self.next.clone();
            let spawn = std::thread::Builder::new()
                .name("glide-settings-fonts".into())
                .spawn(move || {
                    while rx.recv().is_ok() {
                        let Some(job) = next.lock_recover().take() else {
                            continue;
                        };
                        let reset = stamps_changed(&job.stamps);
                        let files = job.read(reset);
                        if next.lock_recover().is_some() {
                            continue;
                        }
                        let _ = slint::invoke_from_event_loop(move || {
                            crate::UI_STATE.with_borrow_mut(|slot| {
                                let Some(state) = slot
                                    .as_mut()
                                    .filter(|s| s.font_loader.version == job.version)
                                else {
                                    return;
                                };
                                let pair = state
                                    .font_manager
                                    .apply_prepared(&job.zh, &job.en, files, reset);
                                state.apply_resolved_font_pair(pair);
                            })
                        });
                    }
                });
            if spawn.is_err() {
                return;
            }
            self.wake = Some(tx);
        }
        *self.next.lock_recover() = Some(job);
        if let Some(wake) = self.wake.as_ref() {
            let _ = wake.try_send(());
        }
    }
}

impl FontManager {
    fn make_job(&self, version: u64, zh: &str, en: &str) -> FontJob {
        let state = self.inner.lock_recover();
        FontJob {
            version,
            zh: normalize_font_id(zh),
            en: normalize_en_font_id(en),
            catalog: state.catalog.clone(),
            stamps: state
                .registered
                .values()
                .flat_map(|r| r.stamps.iter().cloned())
                .collect(),
            registered: state.registered.keys().cloned().collect(),
        }
    }

    pub(crate) fn new(catalog: Arc<[FontCatalogEntry]>) -> Self {
        Self {
            inner: Mutex::new(FontManagerState {
                catalog,
                collection: None,
                default_hani_fallbacks: Vec::new(),
                registered: HashMap::new(),
                registered_paths: HashSet::new(),
                registrations_reset: false,
                active_fallback_family: None,
            }),
        }
    }

    pub(crate) fn update_catalog(&self, catalog: Arc<[FontCatalogEntry]>) {
        let mut state = self.inner.lock_recover();
        let stale = state.registered.keys().any(|id| {
            let previous = find_font_by_id(&state.catalog, id);
            let next = find_font_by_id(&catalog, id);
            next.is_none() || previous != next
        });
        if stale {
            Self::reset_registrations(&mut state);
        }
        state.catalog = catalog;
    }

    fn reset_registrations(state: &mut FontManagerState) {
        // fontique may share a family across several files. Reset our custom
        // registrations together and let apply_pair reload the active pair.
        if let Some(collection) = state.collection.as_mut() {
            collection.clear();
        }
        state.registered.clear();
        state.registered_paths.clear();
        state.active_fallback_family = None;
        state.registrations_reset = true;
    }

    fn ensure_collection(state: &mut FontManagerState) -> bool {
        if state.collection.is_some() {
            return true;
        }
        use slint::fontique_012::fontique::{Collection, CollectionOptions, FallbackKey, Script};
        let mut collection = Collection::new(CollectionOptions {
            shared: true,
            system_fonts: true,
        });
        let hani_key = FallbackKey::new(Script::from_bytes(*b"Hani"), None);
        let default_hani_fallbacks: Vec<_> = collection.fallback_families(hani_key).collect();
        if slint::fontique_012::set_shared_collection(collection.clone()).is_err() {
            return false;
        }
        state.default_hani_fallbacks = default_hani_fallbacks;
        state.collection = Some(collection);
        true
    }

    fn register_entry(
        state: &mut FontManagerState,
        entry: &FontCatalogEntry,
        prepared: &mut PreparedFiles,
    ) -> Option<(slint::fontique_012::fontique::FamilyId, String)> {
        if let Some(cached) = state.registered.get(&entry.id) {
            return Some((cached.family_id, cached.family_name.clone()));
        }
        let collection = state.collection.as_mut()?;
        let files = prepared.remove(&entry.id)?;
        if files.is_empty() {
            return None;
        }
        let mut first_family = None;
        let mut stamps = Vec::new();
        for PreparedFile {
            path,
            modified,
            bytes,
        } in files
        {
            let key = path.to_string_lossy().to_ascii_lowercase();
            if let Some(modified) = modified {
                stamps.push((path, modified));
            }
            if state.registered_paths.contains(&key) {
                continue;
            }
            let registered = collection.register_fonts(
                slint::fontique_012::fontique::Blob::new(Arc::new(bytes)),
                None,
            );
            if registered.is_empty() {
                continue;
            }
            state.registered_paths.insert(key);
            if first_family.is_none() {
                first_family = registered.first().map(|(fid, _)| *fid);
            }
        }
        let fid = collection.family_id(&entry.family).or(first_family)?;
        let family_name = collection
            .family_name(fid)
            .map(str::to_string)
            .unwrap_or_else(|| entry.family.clone());
        let info = RegisteredFontInfo {
            family_id: fid,
            family_name: family_name.clone(),
            stamps,
        };
        state.registered.insert(entry.id.clone(), info);
        Some((fid, family_name))
    }

    #[cfg(any(debug_assertions, feature = "preview"))]
    pub(crate) fn apply_pair(&self, zh: &str, en: &str) -> ResolvedFontPair {
        let job = self.make_job(0, zh, en);
        let reset = stamps_changed(&job.stamps);
        let files = job.read(reset);
        self.apply_prepared(&job.zh, &job.en, files, reset)
    }

    fn apply_prepared(
        &self,
        requested_zh: &str,
        requested_en: &str,
        mut prepared: PreparedFiles,
        reset: bool,
    ) -> ResolvedFontPair {
        use slint::fontique_012::fontique::{FallbackKey, Script};

        let zh_req = normalize_font_id(requested_zh);
        let en_req = normalize_en_font_id(requested_en);
        let mut state = self.inner.lock_recover();
        let all_system =
            zh_req == SYSTEM_FONT_ID && (en_req == SYSTEM_FONT_ID || en_req == FOLLOW_ZH_FONT_ID);
        if reset {
            Self::reset_registrations(&mut state);
        }
        if all_system && state.collection.is_none() {
            return ResolvedFontPair {
                zh_id: SYSTEM_FONT_ID.to_string(),
                en_id: en_req,
                primary_family: "Segoe UI".to_string(),
                fallback_changed: false,
            };
        }
        let has_collection = Self::ensure_collection(&mut state);

        let mut zh_id = SYSTEM_FONT_ID.to_string();
        let mut zh_info: Option<(slint::fontique_012::fontique::FamilyId, String)> = None;
        if zh_req != SYSTEM_FONT_ID
            && let Some(entry) = find_font_by_id(&state.catalog, &zh_req).cloned()
            && entry.language.supports_chinese()
            && has_collection
            && let Some(info) = Self::register_entry(&mut state, &entry, &mut prepared)
        {
            zh_id = entry.id.clone();
            zh_info = Some(info);
        }

        let target_fid = zh_info.as_ref().map(|(fid, _)| *fid);
        let fallback_changed = std::mem::take(&mut state.registrations_reset)
            || target_fid != state.active_fallback_family;
        if fallback_changed {
            let mut fallbacks = Vec::with_capacity(1 + state.default_hani_fallbacks.len());
            if let Some(fid) = target_fid {
                fallbacks.push(fid);
            }
            for &default_fid in &state.default_hani_fallbacks {
                if !fallbacks.contains(&default_fid) {
                    fallbacks.push(default_fid);
                }
            }
            if let Some(collection) = state.collection.as_mut() {
                let hani_key = FallbackKey::new(Script::from_bytes(*b"Hani"), None);
                collection.set_fallbacks(hani_key, fallbacks.into_iter());
                state.active_fallback_family = target_fid;
            }
        }

        let (en_id, primary_family) = if en_req == FOLLOW_ZH_FONT_ID {
            (
                FOLLOW_ZH_FONT_ID.to_string(),
                zh_info
                    .map(|(_, name)| name)
                    .unwrap_or_else(|| "Segoe UI".to_string()),
            )
        } else if en_req == SYSTEM_FONT_ID {
            (SYSTEM_FONT_ID.to_string(), "Segoe UI".to_string())
        } else if let Some(entry) = find_font_by_id(&state.catalog, &en_req).cloned()
            && entry.language.supports_english()
            && has_collection
            && let Some((_, en_family)) = Self::register_entry(&mut state, &entry, &mut prepared)
        {
            (entry.id.clone(), en_family)
        } else {
            (SYSTEM_FONT_ID.to_string(), "Segoe UI".to_string())
        };

        ResolvedFontPair {
            zh_id,
            en_id,
            primary_family,
            fallback_changed,
        }
    }
}

pub(crate) fn apply_font_pickers_to_settings_window(
    window: &SettingsWindow,
    catalog: &[FontCatalogEntry],
    lists: &FontCatalogLists,
) {
    window.set_font_zh_labels(lists.zh_model());
    window.set_font_en_labels(lists.en_model());
    let zh_idx = lists.zh_index(window.get_dock_font().as_str());
    if window.get_font_zh_index() != zh_idx {
        window.set_font_zh_index(zh_idx);
    }
    let en_idx = lists.en_index(window.get_dock_font_en().as_str());
    if window.get_font_en_index() != en_idx {
        window.set_font_en_index(en_idx);
    }
    let summary = installed_fonts_summary(catalog);
    if window.get_installed_fonts_summary().as_str() != summary {
        window.set_installed_fonts_summary(summary.into());
    }
}

pub(crate) fn apply_font_catalog_to_font_manager(
    window: &FontManagerWindow,
    catalog: &[FontCatalogEntry],
    selected_ids: &HashSet<String>,
) {
    let mut selected_install_count = 0i32;
    let mut selected_remove_count = 0i32;
    let mut selected_install_bytes = 0u64;
    let rows: Vec<FontCatalogItem> = catalog
        .iter()
        .map(|entry| {
            let selected = selected_ids.contains(&entry.id);
            if selected {
                if entry.installed {
                    selected_remove_count += 1;
                } else {
                    selected_install_count += 1;
                    selected_install_bytes =
                        selected_install_bytes.saturating_add(entry.archive_bytes);
                }
            }
            let size_bytes = if entry.installed && entry.total_bytes > 0 {
                entry.total_bytes
            } else {
                entry.archive_bytes
            };
            let detail = if entry.local {
                let files_text = if entry.files.len() <= 2 {
                    entry.files.join(", ")
                } else {
                    format!("{} 个字体文件", entry.files.len())
                };
                if files_text.is_empty() {
                    "本地字体文件".to_string()
                } else {
                    format!("本地 · {files_text}")
                }
            } else if entry.installed {
                format!("云端字体包 · {} 个文件", entry.files.len().max(1))
            } else if entry.license.is_empty() {
                "云端可下载".to_string()
            } else {
                entry.license.clone()
            };
            FontCatalogItem {
                id: entry.id.clone().into(),
                name: entry.name.clone().into(),
                badge: entry.language.badge().into(),
                size_text: format_byte_size(size_bytes).into(),
                installed: entry.installed,
                local: entry.local,
                detail: detail.into(),
                selected,
            }
        })
        .collect();
    let existing = window.get_items();
    if let Some(model) = existing
        .as_any()
        .downcast_ref::<slint::VecModel<FontCatalogItem>>()
    {
        let common = model.row_count().min(rows.len());
        for (idx, row) in rows.iter().take(common).enumerate() {
            if model.row_data(idx).as_ref() != Some(row) {
                model.set_row_data(idx, row.clone());
            }
        }
        if rows.len() > common {
            for row in rows.into_iter().skip(common) {
                model.push(row);
            }
        } else {
            while model.row_count() > common {
                model.remove(model.row_count() - 1);
            }
        }
    } else {
        window.set_items(Rc::new(slint::VecModel::from(rows)).into());
    }
    let mut installed_count = 0i32;
    let mut cloud_count = 0i32;
    for entry in catalog {
        if entry.installed {
            installed_count += 1;
        } else {
            cloud_count += 1;
        }
    }
    if window.get_installed_count() != installed_count {
        window.set_installed_count(installed_count);
    }
    if window.get_cloud_count() != cloud_count {
        window.set_cloud_count(cloud_count);
    }
    update_totals(
        window,
        selected_install_count,
        selected_remove_count,
        selected_install_bytes,
    );
}

pub(crate) fn font_rows(catalog: &[FontCatalogEntry]) -> HashMap<String, usize> {
    catalog
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.clone(), i))
        .collect()
}

pub(crate) fn update_selection(
    window: &FontManagerWindow,
    catalog: &[FontCatalogEntry],
    index: &HashMap<String, usize>,
    selected: &HashSet<String>,
    row: usize,
) {
    let model = window.get_items();
    if let Some(mut item) = model.row_data(row)
        && item.id.as_str() == catalog[row].id
    {
        item.selected = selected.contains(&catalog[row].id);
        model.set_row_data(row, item);
    } else {
        apply_font_catalog_to_font_manager(window, catalog, selected);
        return;
    }
    let (mut install, mut remove, mut bytes) = (0, 0, 0u64);
    for id in selected {
        if let Some(&i) = index.get(id) {
            if catalog[i].installed {
                remove += 1;
            } else {
                install += 1;
                bytes = bytes.saturating_add(catalog[i].archive_bytes);
            }
        }
    }
    update_totals(window, install, remove, bytes);
}

pub(crate) fn clear_selection(
    window: &FontManagerWindow,
    catalog: &[FontCatalogEntry],
    index: &HashMap<String, usize>,
    previously_selected: &HashSet<String>,
    selected: &HashSet<String>,
) {
    let model = window.get_items();
    for id in previously_selected {
        let Some(&row) = index.get(id) else {
            continue;
        };
        if let Some(mut item) = model.row_data(row)
            && item.id.as_str() == catalog[row].id
        {
            item.selected = false;
            model.set_row_data(row, item);
        } else {
            apply_font_catalog_to_font_manager(window, catalog, selected);
            return;
        }
    }
    update_totals(window, 0, 0, 0);
}

fn update_totals(
    window: &FontManagerWindow,
    selected_install_count: i32,
    selected_remove_count: i32,
    selected_install_bytes: u64,
) {
    if window.get_selected_install_count() != selected_install_count {
        window.set_selected_install_count(selected_install_count);
    }
    if window.get_selected_remove_count() != selected_remove_count {
        window.set_selected_remove_count(selected_remove_count);
    }
    let size_text = format_byte_size(selected_install_bytes);
    if window.get_selected_install_size().as_str() != size_text {
        window.set_selected_install_size(size_text.into());
    }
}

pub(crate) fn apply_font_manage_view_to_font_manager(
    window: &FontManagerWindow,
    view: &SettingsFontManageView,
    surface_errors: bool,
) {
    if window.get_busy() != view.busy {
        window.set_busy(view.busy);
    }
    if window.get_active_id().as_str() != view.active_id {
        window.set_active_id(view.active_id.as_str().into());
    }
    let progress = view.progress as f32 / 100.0;
    if (window.get_progress() - progress).abs() > f32::EPSILON {
        window.set_progress(progress);
    }
    if window.get_status().as_str() != view.status {
        window.set_status(view.status.as_str().into());
    }
    if window.get_requires_uac() != view.requires_uac {
        window.set_requires_uac(view.requires_uac);
    }
    if window.get_can_cancel() != view.can_cancel {
        window.set_can_cancel(view.can_cancel);
    }
    if window.get_catalog_loading() != view.catalog_loading {
        window.set_catalog_loading(view.catalog_loading);
    }
    if window.get_catalog_tag().as_str() != view.catalog_tag {
        window.set_catalog_tag(view.catalog_tag.as_str().into());
    }
    if window.get_catalog_source().as_str() != view.catalog_source {
        window.set_catalog_source(view.catalog_source.as_str().into());
    }
    if window.get_catalog_error().as_str() != view.catalog_error {
        window.set_catalog_error(view.catalog_error.as_str().into());
    }
    if surface_errors {
        if !view.error.is_empty() {
            window.set_error_toast(view.error.as_str().into());
        } else if !view.catalog_error.is_empty() && !view.catalog_loading {
            window.set_error_toast(format!("获取云端目录失败：{}", view.catalog_error).into());
        }
    }
}

pub(crate) fn apply_settings_font_family(
    window: &SettingsWindow,
    font_family: &str,
    nudge_relayout: bool,
) {
    if nudge_relayout {
        window.set_font_family("".into());
        let weak = window.as_weak();
        let family = font_family.to_string();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(window) = weak.upgrade() {
                window.set_font_family(family.into());
            }
        });
    } else {
        window.set_font_family(font_family.into());
    }
}

pub(crate) fn apply_notice_font_family(
    dialog: &NoticeDialog,
    font_family: &str,
    nudge_relayout: bool,
) {
    if nudge_relayout {
        dialog.set_font_family("".into());
        let weak = dialog.as_weak();
        let family = font_family.to_string();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(dialog) = weak.upgrade() {
                dialog.set_font_family(family.into());
            }
        });
    } else {
        dialog.set_font_family(font_family.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_preserves_unchanged_fonts_and_invalidates_replaced_or_removed_files() {
        let catalog: Arc<[FontCatalogEntry]> =
            Arc::from([serde_json::from_value(serde_json::json!({
                "id": "custom-face", "name": "Custom", "family": "Custom", "dir": "custom",
                "files": ["custom.ttf"], "license": "", "installed": true
            }))
            .unwrap()]);
        let path = std::env::current_exe().unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        for remove in [false, true] {
            let manager = FontManager::new(catalog.clone());
            {
                let mut state = manager.inner.lock_recover();
                state.registered_paths.insert("custom.ttf".into());
                state.registered.insert(
                    "custom-face".into(),
                    RegisteredFontInfo {
                        family_id: slint::fontique_012::fontique::FamilyId::new(),
                        family_name: "Custom".into(),
                        stamps: vec![(path.clone(), modified)],
                    },
                );
            }
            manager.update_catalog(catalog.clone());
            assert!(!manager.inner.lock_recover().registrations_reset);

            if remove {
                manager.update_catalog(Arc::from([]));
            } else {
                let mut state = manager.inner.lock_recover();
                state.registered.get_mut("custom-face").unwrap().stamps[0].1 =
                    std::time::SystemTime::UNIX_EPOCH;
                assert!(stamps_changed(&state.registered["custom-face"].stamps));
                FontManager::reset_registrations(&mut state);
            }
            let state = manager.inner.lock_recover();
            assert!(state.registered.is_empty() && state.registered_paths.is_empty());
            assert!(state.registrations_reset);
        }
    }
}
