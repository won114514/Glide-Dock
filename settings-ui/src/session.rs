//! One model per child process. Workers never touch a GPUI window.
use crate::{
    fonts::FontPair,
    panel::{Kind, Panel},
    settings::Edit,
    theme::Theme,
};
use dock_core::{
    fonts::FOLLOW_ZH_FONT_ID,
    settings_ipc::*,
    theme::{ResolvedTheme, ThemeMode},
};
use dock_platform_windows::fonts::{load_font_catalog, resolve_font_files};
use gpui::{prelude::*, *};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    io::Read,
    sync::mpsc::Sender,
    time::Duration,
};

pub struct Session {
    pub d: UiBootstrap,
    pub notice: NoticeKind,
    pub feedback: String,
    pub commands: Sender<SettingsCommand>,
    pub toast: Option<(String, bool)>,
    pub dev: bool,
    pub motion: bool,
    pub icon_revision: u64,
    windows: HashMap<Kind, WindowHandle<Panel>>,
    opening: HashSet<Kind>,
    loaded: HashMap<(std::path::PathBuf, Option<std::time::SystemTime>, u64), String>,
    font_request: u64,
    catalog_pending: bool,
    message_id: u64,
}

impl Session {
    pub fn new(d: UiBootstrap, commands: Sender<SettingsCommand>, dev: bool) -> Self {
        let notice = if let UiLaunchMode::Notice(kind) = d.mode {
            kind
        } else {
            NoticeKind::ElevatedWarning
        };
        Self {
            d,
            notice,
            commands,
            dev,
            feedback: String::new(),
            toast: None,
            motion: dock_platform_windows::animations_enabled(),
            icon_revision: 0,
            windows: HashMap::new(),
            opening: HashSet::new(),
            loaded: HashMap::new(),
            font_request: 0,
            catalog_pending: false,
            message_id: 0,
        }
    }
    pub fn theme(&self) -> Theme {
        let a = &self.d.values.appearance;
        Theme::new(
            a.theme.resolve(!self.d.system_dark) == ResolvedTheme::Dark,
            a.accent,
        )
    }
    pub fn animating(&self) -> bool {
        let m = &self.d.values.motion;
        !self.dev && m.enabled && (!m.respect_reduced_motion || self.motion)
    }
    pub fn send(&self, c: SettingsCommand) {
        if !self.dev {
            let _ = self.commands.send(c);
        }
    }
    pub fn edit(&mut self, edit: Edit, cx: &mut Context<Self>) {
        let reload = matches!(edit, Edit::Chinese(_) | Edit::English(_));
        let cmd = edit.apply(&mut self.d);
        self.send(cmd);
        if reload {
            self.fonts(cx)
        }
        cx.notify()
    }
    pub fn apply_pack(&mut self, id: String, cx: &mut Context<Self>) {
        // A slider may be dragged while the host is applying a pack. Its full
        // settings snapshot must contain the newly requested pack ID.
        self.d.values.appearance.icon_pack.clone_from(&id);
        self.send(SettingsCommand::ApplyIconPack(id));
        cx.notify()
    }
    pub fn message(&mut self, msg: String, error: bool, cx: &mut Context<Self>) {
        self.message_id += 1;
        let id = self.message_id;
        self.toast = (!msg.is_empty()).then_some((msg, error));
        cx.notify();
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = weak.update(cx, |s, cx| {
                if s.message_id == id {
                    s.toast = None;
                    cx.notify()
                }
            });
        })
        .detach();
    }
    pub fn open(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if self.dev {
            return;
        }
        if let Some(&window) = self.windows.get(&kind) {
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, w, _| w.activate_window());
            });
            return;
        }
        if !self.opening.insert(kind) {
            return;
        }
        let session = cx.entity();
        let options = kind.options(self, cx, false);
        let opening = cx.open_window(options, move |window, cx| {
            cx.new(|cx| Panel::new(session, kind, window, cx))
        });
        cx.spawn(async move |weak, cx| {
            let result = opening.await;
            let _ = weak.update(cx, move |s, cx| {
                s.opening.remove(&kind);
                match result {
                    Ok(handle) => {
                        if kind.attached()
                            && !s.windows.contains_key(&Kind::Settings)
                            && !s.opening.contains(&Kind::Settings)
                        {
                            cx.defer(move |cx| {
                                let _ = handle.update(cx, |_, w, _| w.remove_window());
                            });
                        } else {
                            s.windows.insert(kind, handle);
                            if kind == Kind::Settings || kind == Kind::Fonts {
                                s.ensure_catalog(cx)
                            }
                        }
                    }
                    Err(err) => {
                        let msg = format!("无法打开{}。{err}", kind.title());
                        if s.windows.is_empty() {
                            dock_platform_windows::show_message(
                                Default::default(),
                                "Glide-Dock",
                                &msg,
                                true,
                            );
                            cx.quit()
                        } else {
                            s.message(msg, true, cx)
                        }
                    }
                }
            });
        })
        .detach();
    }
    pub fn closed(&mut self, id: WindowId, cx: &mut Context<Self>) {
        let main = self
            .windows
            .get(&Kind::Settings)
            .is_some_and(|h| h.window_id() == id);
        self.windows.retain(|_, h| h.window_id() != id);
        if main {
            for (&kind, &handle) in &self.windows {
                if kind.attached() {
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                    });
                }
            }
        }
        if self.windows.is_empty() && self.opening.is_empty() {
            cx.quit()
        }
    }
    fn appearance(
        &mut self,
        theme: Option<ThemeMode>,
        accent: Option<dock_core::theme::AccentColor>,
        dark: Option<bool>,
    ) {
        if let Some(t) = theme {
            self.d.values.appearance.theme = t
        }
        if let Some(a) = accent {
            self.d.values.appearance.accent = a
        }
        if let Some(d) = dark {
            self.d.system_dark = d
        }
    }
    pub fn event(&mut self, event: DockToUiEvent, cx: &mut Context<Self>) {
        match event {
            DockToUiEvent::CloseUi => {
                cx.quit();
                return;
            }
            DockToUiEvent::UpdateSettings(u) => {
                let u = *u;
                let fonts = u.available_fonts.is_some()
                    || u.values.as_ref().is_some_and(|v| {
                        v.appearance.dock_font != self.d.values.appearance.dock_font
                            || v.appearance.dock_font_en != self.d.values.appearance.dock_font_en
                    });
                if let Some(x) = u.values {
                    self.d.values = x
                }
                if let Some(tray) = u.tray_appearance {
                    tray.apply(&mut self.d.values.appearance);
                }
                if let Some(x) = u.available_fonts {
                    self.catalog_pending = false;
                    self.d.available_fonts = x
                }
                if let Some(x) = u.font_manage {
                    self.d.font_manage = x
                }
                if let Some(x) = u.icon_packs {
                    self.icon_revision += 1;
                    self.d.icon_packs = x
                }
                if let Some(x) = u.dock_item_icons {
                    self.icon_revision += 1;
                    self.d.dock_item_icons = x
                }
                if let Some(x) = u.icon_manage {
                    self.d
                        .values
                        .appearance
                        .icon_pack
                        .clone_from(&x.active_pack_id);
                    self.d.icon_manage = x
                }
                if let Some(x) = u.announcements_view {
                    self.d.announcements_view = x
                }
                if let Some(x) = u.diagnostics_view {
                    self.d.diagnostics_view = x
                }
                if let Some(x) = u.toggle_hotkey_status {
                    self.d.toggle_hotkey_status = x
                }
                if let Some(x) = u.update_view {
                    self.d.update_view = x
                }
                if let Some((enabled, mode)) = u.startup {
                    self.d.startup_enabled = enabled;
                    self.d.startup_mode = mode
                }
                if let Some(x) = u.system_dark {
                    self.d.system_dark = x
                }
                if let Some(x) = u.error {
                    self.message(
                        x,
                        !matches!(u.tone.as_deref(), Some("success" | "info")),
                        cx,
                    )
                }
                if fonts {
                    self.fonts(cx)
                }
                if u.show || u.open_font_manager {
                    self.open(Kind::Settings, cx)
                }
                if u.open_font_manager {
                    self.open(Kind::Fonts, cx)
                }
            }
            DockToUiEvent::UpdateWindow(u) => {
                self.appearance(u.theme, u.accent, u.system_dark);
                if let Some(view) = u.view {
                    self.d.update_view = view
                }
                if u.show {
                    self.open(Kind::Update, cx)
                }
            }
            DockToUiEvent::UpdateAnnouncementWindow(u) => {
                self.appearance(u.theme, u.accent, u.system_dark);
                if let Some(item) = u.item {
                    self.d.popup_announcement = Some(item)
                }
                if u.show && self.d.popup_announcement.is_some() {
                    self.open(Kind::Announcement, cx)
                }
            }
            DockToUiEvent::UpdateNotice(u) => {
                self.appearance(u.theme, None, u.system_dark);
                if let Some(k) = u.kind
                    && k != self.notice
                {
                    self.notice = k;
                    // Only a change of notice type should reset the window.
                    // Preserve a user's size and scroll on a theme update.
                    if let Some(&handle) = self.windows.get(&Kind::Notice) {
                        let options = Kind::Notice.options(self, cx, false);
                        cx.defer(move |cx| {
                            let _ = handle.update(cx, |p, w, cx| {
                                p.scroll = ScrollHandle::new();
                                if !w.is_maximized()
                                    && let Some(bounds) = options.window_bounds
                                {
                                    w.resize(bounds.get_bounds().size);
                                }
                                cx.notify();
                            });
                        });
                    }
                }
                if let Some(text) = u.feedback {
                    self.feedback = text
                }
                if u.show {
                    self.open(Kind::Notice, cx)
                }
            }
        }
        cx.notify()
    }

    fn ensure_catalog(&mut self, cx: &mut Context<Self>) {
        if self.catalog_pending
            || !self.d.available_fonts.is_empty()
            || self.d.font_manage.catalog_loading
        {
            return;
        }
        self.catalog_pending = true;
        cx.spawn(async move |weak, cx| {
            let entries = cx.background_spawn(async { load_font_catalog() }).await;
            let _ = weak.update(cx, |s, cx| {
                if s.catalog_pending {
                    s.catalog_pending = false;
                    s.d.available_fonts = entries;
                    s.fonts(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    pub fn fonts(&mut self, cx: &mut Context<Self>) {
        self.load_fonts(cx, resolve_font_files)
    }

    pub(crate) fn load_fonts(
        &mut self,
        cx: &mut Context<Self>,
        files: fn(&dock_core::fonts::FontCatalogEntry) -> Vec<std::path::PathBuf>,
    ) {
        self.font_request += 1;
        let request = self.font_request;
        let a = &self.d.values.appearance;
        let zh = a.dock_font.as_id();
        let en = a.dock_font_en.as_id();
        let follow = en == FOLLOW_ZH_FONT_ID;
        let entries: Vec<_> = self
            .d
            .available_fonts
            .iter()
            .filter(|f| {
                f.installed
                    && ((f.id == zh && f.language.supports_chinese())
                        || (f.id == en && f.language.supports_english()))
            })
            .cloned()
            .collect();
        if entries.is_empty() {
            cx.set_global(FontPair::default());
            return;
        }
        let zh = zh.to_owned();
        let en = en.to_owned();
        let loaded = self.loaded.clone();
        cx.spawn(async move |weak, cx| {
            let prepared = cx
                .background_spawn(async move {
                    const MAX: u64 = 80 * 1024 * 1024;
                    let mut result = Vec::new();
                    for entry in entries {
                        for path in files(&entry) {
                            let Ok(file) = std::fs::File::open(&path) else {
                                continue;
                            };
                            let Ok(meta) = file.metadata() else { continue };
                            if !(1..=MAX).contains(&meta.len()) {
                                continue;
                            }
                            let stamp = (path, meta.modified().ok(), meta.len());
                            let mut bytes = Vec::new();
                            let family = if let Some(family) = loaded.get(&stamp) {
                                family.clone()
                            } else {
                                if file.take(MAX + 1).read_to_end(&mut bytes).ok()
                                    != Some(meta.len() as usize)
                                {
                                    continue;
                                }
                                // Catalog labels and local folder names need not be OpenType family names.
                                dock_platform_windows::text::inspect_font_file(&stamp.0)
                                    .map(|m| m.family)
                                    .unwrap_or_else(|_| entry.family.clone())
                            };
                            result.push((entry.id.clone(), family, stamp, bytes));
                        }
                    }
                    result
                })
                .await;
            let _ = weak.update(cx, |s, cx| {
                if s.font_request != request {
                    return;
                }
                let mut families = HashMap::new();
                for (id, family, stamp, bytes) in prepared {
                    if !bytes.is_empty() {
                        if cx.text_system().add_fonts(vec![Cow::Owned(bytes)]).is_err() {
                            continue;
                        }
                        s.loaded.insert(stamp, family.clone());
                    }
                    families.insert(id, family);
                }
                cx.set_global(FontPair::new(
                    families.get(&zh).map(String::as_str),
                    families.get(&en).map(String::as_str),
                    follow,
                ));
                cx.notify()
            });
        })
        .detach()
    }
}
