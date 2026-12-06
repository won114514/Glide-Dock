//! Font catalog lists, on-demand fontique registration, and live Slint font switching.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use dock_core::LockRecover;
use dock_core::fonts::{
    FOLLOW_ZH_FONT_ID, FontCatalogEntry, SYSTEM_FONT_ID, format_byte_size, normalize_en_font_id,
    normalize_font_id,
};
use dock_core::settings_ipc::{SettingsCommand, SettingsFontManageView};
use dock_platform_windows::fonts::{find_font_by_id, resolve_font_files};
use slint::ComponentHandle;

use crate::{FontCatalogItem, NoticeDialog, SettingsWindow};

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

pub(crate) struct ResolvedFontPair {
    pub(crate) zh_id: String,
    pub(crate) en_id: String,
    pub(crate) primary_family: String,
    pub(crate) fallback_changed: bool,
}

pub(crate) struct FontManager {
    inner: Mutex<FontManagerState>,
}

#[derive(Default)]
struct FontManagerState {
    catalog: Vec<FontCatalogEntry>,
    collection: Option<slint::fontique_012::fontique::Collection>,
    default_hani_fallbacks: Vec<slint::fontique_012::fontique::FamilyId>,
    registered: HashMap<String, (slint::fontique_012::fontique::FamilyId, String)>,
    active_fallback_family: Option<slint::fontique_012::fontique::FamilyId>,
}

impl FontManager {
    pub(crate) fn new(catalog: Vec<FontCatalogEntry>) -> Self {
        Self {
            inner: Mutex::new(FontManagerState {
                catalog,
                ..FontManagerState::default()
            }),
        }
    }

    pub(crate) fn update_catalog(&self, catalog: Vec<FontCatalogEntry>) {
        let mut state = self.inner.lock_recover();
        state.catalog = catalog;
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
    ) -> Option<(slint::fontique_012::fontique::FamilyId, String)> {
        if let Some(cached) = state.registered.get(&entry.id) {
            return Some(cached.clone());
        }
        let collection = state.collection.as_mut()?;
        let paths = resolve_font_files(entry);
        let mut first_family = None;
        for path in paths {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let registered = collection.register_fonts(
                slint::fontique_012::fontique::Blob::new(Arc::new(bytes)),
                None,
            );
            if first_family.is_none() {
                first_family = registered.first().map(|(fid, _)| *fid);
            }
        }
        let fid = collection.family_id(&entry.family).or(first_family)?;
        let family_name = collection
            .family_name(fid)
            .map(str::to_string)
            .unwrap_or_else(|| entry.family.clone());
        let info = (fid, family_name);
        state.registered.insert(entry.id.clone(), info.clone());
        Some(info)
    }

    pub(crate) fn apply_pair(&self, requested_zh: &str, requested_en: &str) -> ResolvedFontPair {
        use slint::fontique_012::fontique::{FallbackKey, Script};

        let zh_req = normalize_font_id(requested_zh);
        let en_req = normalize_en_font_id(requested_en);
        let mut state = self.inner.lock_recover();
        let has_collection = Self::ensure_collection(&mut state);

        let mut zh_id = SYSTEM_FONT_ID.to_string();
        let mut zh_info: Option<(slint::fontique_012::fontique::FamilyId, String)> = None;
        if zh_req != SYSTEM_FONT_ID
            && let Some(entry) = find_font_by_id(&state.catalog, &zh_req).cloned()
            && entry.language.supports_chinese()
            && has_collection
            && let Some(info) = Self::register_entry(&mut state, &entry)
        {
            zh_id = entry.id.clone();
            zh_info = Some(info);
        }

        let target_fid = zh_info.as_ref().map(|(fid, _)| *fid);
        let fallback_changed = target_fid != state.active_fallback_family;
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
            && let Some((_, en_family)) = Self::register_entry(&mut state, &entry)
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

pub(crate) fn apply_font_catalog_to_window(
    window: &SettingsWindow,
    catalog: &[FontCatalogEntry],
    lists: &FontCatalogLists,
) {
    apply_font_catalog_to_window_with_selection(window, catalog, lists, &HashSet::new());
}

pub(crate) fn apply_font_catalog_to_window_with_selection(
    window: &SettingsWindow,
    catalog: &[FontCatalogEntry],
    lists: &FontCatalogLists,
    selected_ids: &HashSet<String>,
) {
    window.set_dock_zh_labels(lists.zh_model());
    window.set_dock_en_labels(lists.en_model());
    window.set_settings_zh_labels(lists.zh_model());
    window.set_settings_en_labels(lists.en_model());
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
            FontCatalogItem {
                id: entry.id.clone().into(),
                name: entry.name.clone().into(),
                badge: entry.language.badge().into(),
                size_text: format_byte_size(size_bytes).into(),
                installed: entry.installed,
                selected,
            }
        })
        .collect();
    window.set_font_library_items(Rc::new(slint::VecModel::from(rows)).into());
    window.set_font_selected_install_count(selected_install_count);
    window.set_font_selected_remove_count(selected_remove_count);
    window.set_font_selected_install_size(format_byte_size(selected_install_bytes).into());
    window.set_dock_zh_index(lists.zh_index(window.get_dock_font().as_str()));
    window.set_dock_en_index(lists.en_index(window.get_dock_font_en().as_str()));
    window.set_settings_zh_index(lists.zh_index(window.get_font_id().as_str()));
    window.set_settings_en_index(lists.en_index(window.get_font_en_id().as_str()));
}

pub(crate) fn apply_font_manage_view(window: &SettingsWindow, view: &SettingsFontManageView) {
    window.set_font_manage_busy(view.busy);
    window.set_font_manage_active_id(view.active_id.clone().into());
    window.set_font_manage_progress(view.progress as f32 / 100.0);
    window.set_font_manage_status(view.status.clone().into());
    window.set_font_manage_requires_uac(view.requires_uac);
    window.set_font_manage_can_cancel(view.can_cancel);
    window.set_font_catalog_loading(view.catalog_loading);
    window.set_font_catalog_tag(view.catalog_tag.clone().into());
    window.set_font_catalog_source(view.catalog_source.clone().into());
    window.set_font_catalog_error(view.catalog_error.clone().into());
}

pub(crate) fn apply_settings_ui_font_props(
    window: &SettingsWindow,
    font_id: &str,
    font_en_id: &str,
    font_family: &str,
    lists: &FontCatalogLists,
    nudge_relayout: bool,
) {
    window.set_font_id(font_id.into());
    window.set_font_en_id(font_en_id.into());
    window.set_settings_zh_index(lists.zh_index(font_id));
    window.set_settings_en_index(lists.en_index(font_en_id));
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

pub(crate) fn apply_settings_font_selection(
    window: &SettingsWindow,
    req_zh: &str,
    req_en: &str,
    lists: &FontCatalogLists,
    manager: &FontManager,
    commands: &Sender<SettingsCommand>,
) {
    let prev_family = window.get_font_family().to_string();
    let resolved = manager.apply_pair(req_zh, req_en);
    let nudge = resolved.fallback_changed && resolved.primary_family == prev_family;
    apply_settings_ui_font_props(
        window,
        &resolved.zh_id,
        &resolved.en_id,
        &resolved.primary_family,
        lists,
        nudge,
    );
    crate::apply_ui_font_state(&resolved, nudge);
    window.set_status_message("已保存设置窗口字体设置。".into());
    let _ = commands.send(SettingsCommand::SetFonts {
        zh_id: resolved.zh_id,
        en_id: resolved.en_id,
    });
}
