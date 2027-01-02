//! Window lifecycle, local input state and routing. The Dock remains the only config writer.
#[cfg(test)]
#[path = "navigation_tests.rs"]
mod navigation_tests;
#[path = "wheel.rs"]
mod wheel;
pub use wheel::ScrollArea;

use crate::{
    assets,
    components::Ui,
    hotkey::{HotkeyPollOutcome, HotkeyRecorder},
    native::{Chrome, Picker},
    session::Session,
    settings::{Edit, Page},
};
use dock_core::settings_ipc::SettingsCommand as Cmd;
use dock_ui::input::TextInput;
use dock_ui::motion::{ControlId, Motion, Track};
use gpui::{prelude::*, *};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Settings,
    Fonts,
    Icons,
    Update,
    Announcement,
    Notice,
}
impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Settings => "Glide-Dock",
            Self::Fonts => "字体资源管理器",
            Self::Icons => "图标与图标包",
            Self::Update => "软件更新",
            Self::Announcement => "官方公告",
            Self::Notice => "Glide-Dock 提示",
        }
    }
    pub fn attached(self) -> bool {
        matches!(self, Self::Icons | Self::Fonts)
    }
    pub fn short_notice(self, session: &Session) -> bool {
        self == Self::Notice
            && session.notice == dock_core::settings_ipc::NoticeKind::ElevatedWarning
    }

    pub fn options(self, session: &Session, cx: &App, hidden: bool) -> WindowOptions {
        let (mut x, mut y) = match self {
            Self::Settings => (1000., 700.),
            Self::Fonts => (810., 630.),
            Self::Icons => (890., 660.),
            Self::Update => (570., 480.),
            Self::Announcement => (590., 480.),
            Self::Notice if self.short_notice(session) => (484., 288.),
            Self::Notice => (610., 510.),
        };
        if !hidden && let Some(screen) = cx.primary_display() {
            let space = screen.bounds().size;
            x = f32::min(x, (f32::from(space.width) - 32.).max(360.));
            y = f32::min(y, (f32::from(space.height) - 70.).max(300.));
        }
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(x), px(y)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some(self.title().into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_min_size: Some(size(
                px(380.),
                px(if self == Self::Notice { 260. } else { 310. }),
            )),
            show: !hidden,
            focus: !hidden,
            ..Default::default()
        }
    }
}
#[derive(Clone)]
pub enum Action {
    Edit(Edit),
    Send(Cmd),
    Show(Kind),
    Page(Page),
    Locate(Page, &'static str),
    Pick(Picker),
    Confirm(&'static str, &'static str, Cmd),
    Accept,
    Back,
    NavigateBack,
    Close,
    Search,
    Clear,
    Menu(Box<Menu>),
    Advanced,
    Record,
    Filter(usize),
    Tab(usize),
    SelectFont(String),
    ClearFonts,
    ChooseIcon(u32, String),
    LeavePicker,
    GridPage(usize),
    SetIcon(String),
    Announcement(Cmd),
    Copy(String),
}
impl From<Cmd> for Action {
    fn from(x: Cmd) -> Self {
        Self::Send(x)
    }
}
impl From<Edit> for Action {
    fn from(x: Edit) -> Self {
        Self::Edit(x)
    }
}
impl From<Picker> for Action {
    fn from(x: Picker) -> Self {
        Self::Pick(x)
    }
}
#[derive(Clone)]
pub struct Menu {
    pub name: &'static str,
    pub anchor: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    pub options: Vec<(String, Action)>,
    pub selected: usize,
    pub cursor: usize,
}
pub struct IconPicker {
    pub id: u32,
    pub name: String,
    pub pack: String,
    pub pending: bool,
    entries: Vec<(String, PathBuf)>,
    filtered: Option<Vec<usize>>,
}
impl IconPicker {
    pub fn new(id: u32, name: String, pack: String) -> Self {
        Self {
            id,
            name,
            pack,
            pending: true,
            entries: Vec::new(),
            filtered: None,
        }
    }

    pub fn loaded(&mut self, entries: Vec<(String, PathBuf)>, query: &str) {
        self.entries = entries;
        self.pending = false;
        self.filter(query);
    }

    // Thumbnail batches and hover animations redraw the same page many times.
    // Only rescan the pack when the query or the list of files changes.
    fn filter(&mut self, query: &str) {
        let query = query.trim();
        self.filtered = (!query.is_empty()).then(|| {
            let query = query.to_lowercase();
            self.entries
                .iter()
                .enumerate()
                .filter_map(|(i, (name, _))| name.to_lowercase().contains(&query).then_some(i))
                .collect()
        });
    }

    pub fn matches(&self) -> impl ExactSizeIterator<Item = &(String, PathBuf)> {
        let len = self.filtered.as_ref().map_or(self.entries.len(), Vec::len);
        (0..len).map(|i| {
            let index = self.filtered.as_ref().map_or(i, |indices| indices[i]);
            &self.entries[index]
        })
    }
}
type Thumbnails = HashMap<(String, u32), Option<Arc<RenderImage>>>;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Visit {
    page: Page,
    offset: Point<Pixels>,
    tab: usize,
    filter: usize,
}

/// At most one entry per page, with the most recently left page on top.
#[derive(Default)]
struct PageHistory(Vec<Visit>);

impl PageHistory {
    fn take(&mut self, page: Page) -> Visit {
        if let Some(index) = self.0.iter().position(|v| v.page == page) {
            self.0.remove(index)
        } else {
            Visit {
                page,
                ..Default::default()
            }
        }
    }

    fn enter(&mut self, current: Visit, page: Page) -> Visit {
        if current.page == page {
            return current;
        }
        let destination = self.take(page);
        // Selecting About in a child acts like returning to its parent.
        if current.page.parent() != page {
            self.0.push(current);
        }
        destination
    }

    fn back(&mut self, page: Page) -> Option<Visit> {
        // A search result can open a child without ever visiting About.
        if page != page.parent() {
            Some(self.take(page.parent()))
        } else {
            self.0.pop()
        }
    }
}

pub struct Panel {
    pub session: Entity<Session>,
    pub kind: Kind,
    pub page: Page,
    pub input: Entity<TextInput>,
    pub focus: FocusHandle,
    pub scroll: ScrollHandle,
    pub rail_scroll: ScrollHandle,
    wheel: Option<wheel::Glide>,
    history: PageHistory,
    search_origin: Option<Point<Pixels>>,
    pub list_scroll: ScrollHandle,
    pub advanced: bool,
    pub tab: usize,
    pub filter: usize,
    pub menu: Option<Menu>,
    pub confirm: Option<(&'static str, &'static str, Cmd)>,
    pub recording: Option<String>,
    pub selected: HashSet<String>,
    pub picker: Option<IconPicker>,
    pub grid_page: usize,
    pub drag: Option<crate::glass_controls::SliderDrag>,
    pub press: Option<&'static str>,
    pub caption_hover: Option<&'static str>,
    pub switch_drag: Option<crate::glass_controls::SwitchDrag>,
    pub tab_drag: Option<crate::glass_controls::TabDrag>,
    pub popup_pane: crate::material::LastPane,
    pub toast_pane: crate::material::LastPane,
    pub capsules: crate::capsule::Cache,
    #[cfg(any(all(debug_assertions, feature = "capture"), feature = "preview", test))]
    pub preview_dt: Option<Duration>,
    pub scroll_grab: Option<Pixels>,
    pub target: Option<&'static str>,
    pub motion: Motion,
    pub nav_search: bool,
    pub search_index: usize,
    pub search_results: Vec<(Page, &'static str)>,
    pub scrollbar_hover: bool,
    pub button_down: Option<ControlId>,
    pub hover: Option<ControlId>,
    pub target_pending: bool,
    pub images: RefCell<Thumbnails>,
    pub pending: RefCell<Vec<(String, u32)>>,
    image_generation: u64,
    pub codes: [Option<Arc<RenderImage>>; 2],
    chrome: Chrome,
    hotkey: HotkeyRecorder,
    hotkey_task: Option<Task<()>>,
    diagnostic: Option<Task<()>>,
    was_busy: bool,
    last_query: String,
}
impl Panel {
    pub fn new(
        session: Entity<Session>,
        kind: Kind,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
        let focus = cx.focus_handle();
        w.focus(&focus, cx);
        let hint = match kind {
            Kind::Fonts => "搜索字体",
            Kind::Icons => "搜索图标",
            _ => "搜索设置项",
        };
        let input = cx.new(|cx| TextInput::search(hint, crate::fonts::text_runs, cx));
        if matches!(kind, Kind::Settings | Kind::Fonts | Kind::Icons) {
            let handle = input.read(cx).focus.clone();
            cx.on_focus(&handle, w, |p, _, cx| {
                // The Back and clear buttons take focus on mouse down, before
                // their click. Keep even an empty search open until dismissed.
                p.nav_search = true;
                cx.notify();
            })
            .detach();
            cx.on_blur(&handle, w, |_, _, cx| cx.notify()).detach();
        }
        cx.observe(&input, |p, i, cx| {
            let text = &i.read(cx).text;
            if *text != p.last_query {
                p.last_query.clone_from(text);
                p.search_index = 0;
                if p.kind == Kind::Settings {
                    p.search_results = crate::pages::results(text);
                }
                if p.kind == Kind::Settings && text.is_empty() {
                    p.restore_search_origin();
                } else {
                    p.start_search();
                }
                p.grid_page = 0;
                if let Some(picker) = &mut p.picker
                    && !picker.pending
                {
                    picker.filter(text);
                    p.reset_images()
                }
            }
            cx.notify()
        })
        .detach();
        let mut icon_revision = session.read(cx).icon_revision;
        cx.observe(&session, move |p, entity, cx| {
            let revision = entity.read(cx).icon_revision;
            if p.kind == Kind::Icons && revision != icon_revision {
                icon_revision = revision;
                if !p.picker.as_ref().is_some_and(|picker| picker.pending) {
                    p.reset_images();
                }
            }
            let state = &entity.read(cx).d;
            if p.kind == Kind::Fonts {
                if p.was_busy && !state.font_manage.busy {
                    p.selected.clear()
                }
                p.was_busy = state.font_manage.busy;
                p.selected
                    .retain(|id| state.available_fonts.iter().any(|f| &f.id == id));
            }
            if p.kind == Kind::Icons
                && p.picker.as_ref().is_some_and(|pick| {
                    pick.pack != state.icon_manage.active_pack_id
                        || !state.dock_item_icons.iter().any(|i| i.id == pick.id)
                })
            {
                p.picker = None;
            }
            cx.notify()
        })
        .detach();
        cx.observe_window_activation(w, |p, w, cx| {
            if !w.is_window_active() {
                p.stop_wheel();
                p.cancel_recording(cx);
                p.caption_hover = None;
                p.hover = None;
                p.menu = None;
                p.end_drag();
            } else {
                let enabled = dock_platform_windows::animations_enabled();
                if p.session.read(cx).motion != enabled {
                    p.session.update(cx, |s, cx| {
                        s.motion = enabled;
                        cx.notify()
                    });
                }
            }
            cx.notify()
        })
        .detach();
        cx.on_release(|p, cx| {
            if p.recording.is_some() {
                p.session.read(cx).send(Cmd::SuspendHotkeys(false))
            }
        })
        .detach();
        Self {
            session,
            kind,
            page: Page::General,
            input,
            focus,
            scroll: ScrollHandle::new(),
            rail_scroll: ScrollHandle::new(),
            wheel: None,
            history: PageHistory::default(),
            search_origin: None,
            list_scroll: ScrollHandle::new(),
            advanced: false,
            tab: 0,
            filter: 0,
            menu: None,
            confirm: None,
            recording: None,
            selected: HashSet::new(),
            picker: None,
            grid_page: 0,
            drag: None,
            press: None,
            caption_hover: None,
            switch_drag: None,
            tab_drag: None,
            popup_pane: Default::default(),
            toast_pane: Default::default(),
            capsules: Default::default(),
            #[cfg(any(all(debug_assertions, feature = "capture"), feature = "preview", test))]
            preview_dt: None,
            scroll_grab: None,
            target: None,
            motion: Motion::default(),
            nav_search: false,
            search_index: 0,
            search_results: Vec::new(),
            scrollbar_hover: false,
            button_down: None,
            hover: None,
            target_pending: false,
            images: Default::default(),
            pending: Default::default(),
            image_generation: 0,
            codes: [None, None],
            chrome: Default::default(),
            hotkey: Default::default(),
            hotkey_task: None,
            diagnostic: None,
            was_busy: false,
            last_query: String::new(),
        }
    }
    pub fn reset_images(&mut self) {
        self.image_generation += 1;
        self.images.borrow_mut().clear();
        self.pending.borrow_mut().clear()
    }
    fn thumbnails(&self, cx: &mut Context<Self>) {
        if self.pending.borrow().is_empty() {
            return;
        }
        let mut tasks = std::mem::take(&mut *self.pending.borrow_mut()).into_iter();
        let generation = self.image_generation;
        cx.spawn(async move |weak, cx| {
            while !tasks.as_slice().is_empty() {
                let todo = tasks.by_ref().take(12).collect::<Vec<_>>();
                let decoded = cx
                    .background_spawn(async move {
                        let _com = dock_platform_windows::ComGuard::sta();
                        todo.into_iter()
                            .map(|(path, size)| {
                                let img =
                                    dock_platform_windows::extract_icon_thumbnail(&path, size)
                                        .ok()
                                        .and_then(|i| assets::bitmap(i.width, i.height, i.rgba));
                                ((path, size), img)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                if weak
                    .update(cx, |p, cx| {
                        if p.image_generation != generation {
                            return false;
                        }
                        p.images.borrow_mut().extend(decoded);
                        cx.notify();
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        })
        .detach();
    }
    fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        self.hotkey_task = None;
        self.hotkey.stop();
        if self.recording.take().is_some() {
            self.session.read(cx).send(Cmd::SuspendHotkeys(false));
            cx.notify()
        }
    }
    fn record(&mut self, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            self.cancel_recording(cx);
            return;
        }
        self.session.read(cx).send(Cmd::SuspendHotkeys(true));
        self.recording = Some(String::new());
        self.hotkey
            .start(dock_platform_windows::sample_hotkey_keyboard());
        self.hotkey_task = Some(cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(24))
                    .await;
                if weak
                    .update(cx, |p, cx| {
                        match p
                            .hotkey
                            .poll(dock_platform_windows::sample_hotkey_keyboard())
                        {
                            HotkeyPollOutcome::Idle => {}
                            HotkeyPollOutcome::Preview(s) => {
                                p.recording = Some(s);
                                cx.notify()
                            }
                            HotkeyPollOutcome::Rejected(hint) => {
                                p.recording = Some(hint.into());
                                cx.notify()
                            }
                            outcome => {
                                p.recording = None;
                                p.session.update(cx, |s, cx| {
                                    s.send(Cmd::SuspendHotkeys(false));
                                    if let HotkeyPollOutcome::Committed(key) = outcome {
                                        s.edit(Edit::Key(key), cx)
                                    }
                                });
                                cx.notify();
                                return false;
                            }
                        }
                        p.hotkey.is_active()
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        }))
    }
    fn start_search(&mut self) {
        self.stop_wheel();
        if self.kind == Kind::Settings {
            self.caption_hover = None;
            self.search_origin
                .get_or_insert_with(|| self.scroll.offset());
        }
        self.scroll.set_offset(Point::default());
    }

    fn restore_search_origin(&mut self) {
        self.stop_wheel();
        if let Some(offset) = self.search_origin.take() {
            self.scroll.set_offset(offset);
        }
    }

    fn clear(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.press == Some(crate::glass_controls::DISMISS) {
            self.end_drag();
        }
        self.input.update(cx, |q, cx| q.clear(w, cx));
        self.restore_search_origin();
        self.nav_search = false;
        w.focus(&self.focus, cx);
    }

    pub fn can_go_back(&self, cx: &App) -> bool {
        self.kind == Kind::Settings
            && (self.menu.is_some()
                || self.confirm.is_some()
                || self.recording.is_some()
                || self.nav_search
                || !self.input.read(cx).text.is_empty()
                || self.page != self.page.parent()
                || !self.history.0.is_empty())
    }

    fn navigate(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        let current = Visit {
            page: self.page,
            offset: self.search_origin.unwrap_or_else(|| self.scroll.offset()),
            tab: self.tab,
            filter: self.filter,
        };
        let destination = self.history.enter(current, page);
        self.show_visit(destination, w, cx);
    }

    fn show_visit(&mut self, visit: Visit, w: &mut Window, cx: &mut Context<Self>) {
        self.cancel_recording(cx);
        self.clear(w, cx);
        self.target = None;
        self.target_pending = false;
        self.end_drag();
        self.confirm = None;
        self.hover = None;
        let page = visit.page;
        if self.page == page {
            return;
        }
        self.diagnostic = None;
        self.caption_hover = None;
        self.page = page;
        self.filter = visit.filter;
        self.tab = visit.tab;
        self.motion.restart(Track::Page);
        self.scroll = ScrollHandle::new();
        self.scroll.set_offset(visit.offset);
        let s = self.session.read(cx);
        if !s.dev {
            match page {
                Page::Diagnostics => {
                    s.send(Cmd::RefreshDiagnostics);
                    let out = s.commands.clone();
                    self.diagnostic = Some(cx.spawn(async move |_, cx| {
                        loop {
                            cx.background_executor().timer(Duration::from_secs(2)).await;
                            if out.send(Cmd::RefreshDiagnostics).is_err() {
                                break;
                            }
                        }
                    }))
                }
                Page::About => {
                    s.send(Cmd::CheckForUpdatesIfNeeded);
                    s.send(Cmd::CheckAnnouncementsIfNeeded)
                }
                Page::Announcements => s.send(Cmd::CheckAnnouncementsIfNeeded),
                _ => {}
            }
        }
        if page == Page::Support && self.codes[0].is_none() {
            self.codes = [assets::png(assets::WECHAT), assets::png(assets::ALIPAY)]
        }
    }
    fn choose(&mut self, id: u32, name: String, w: &mut Window, cx: &mut Context<Self>) {
        self.clear(w, cx);
        self.reset_images();
        let data = &self.session.read(cx).d.icon_manage;
        let pack = data.active_pack_id.clone();
        if pack.is_empty() {
            return;
        }
        let dir = PathBuf::from(&data.icons_dir).join("packs");
        self.picker = Some(IconPicker::new(id, name, pack.clone()));
        self.grid_page = 0;
        self.scroll = ScrollHandle::new();
        let generation = self.image_generation;
        cx.spawn(async move |weak, cx| {
            let entries = cx
                .background_spawn(async move {
                    dock_platform_windows::list_pack_icon_entries(&dir, &pack)
                })
                .await;
            let _ = weak.update(cx, |p, cx| {
                if p.image_generation == generation
                    && let Some(pick) = &mut p.picker
                {
                    pick.loaded(entries, &p.input.read(cx).text);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    pub fn act(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        self.stop_wheel();
        let back = matches!(action, Action::Back | Action::NavigateBack);
        if self.recording.is_some() && !back && !matches!(action, Action::Record) {
            self.cancel_recording(cx)
        }
        if matches!(&action,Action::Tab(i) if *i!=self.tab)
            || matches!(&action,Action::Filter(i) if *i!=self.filter)
            || matches!(
                action,
                Action::GridPage(_) | Action::LeavePicker | Action::ChooseIcon(_, _)
            )
        {
            self.hover = None;
        }
        if !back {
            self.menu = None
        }
        match action {
            Action::Edit(edit) => self.session.update(cx, |s, cx| s.edit(edit, cx)),
            Action::Send(Cmd::ApplyIconPack(id)) => {
                self.session.update(cx, |s, cx| s.apply_pack(id, cx))
            }
            Action::Send(cmd) => {
                if matches!(cmd, Cmd::QuitDock) {
                    if !self.session.read(cx).dev {
                        let _ = crate::ipc::send_command_blocking(cmd);
                    }
                    w.remove_window();
                } else {
                    self.session.read(cx).send(cmd)
                }
            }
            Action::Show(kind) => self.session.update(cx, |s, cx| s.open(kind, cx)),
            Action::Pick(which) => {
                if self.session.read(cx).dev {
                    return;
                }
                let owner = crate::native::hwnd(w);
                let dir = self.session.read(cx).d.config_dir.clone();
                match which.choose(owner, &dir) {
                    Ok(Some(cmd)) => self.session.read(cx).send(cmd),
                    Ok(None) => {}
                    Err(msg) => self.session.update(cx, |s, cx| s.message(msg, true, cx)),
                }
            }
            Action::Page(page) => self.navigate(page, w, cx),
            Action::Locate(page, key) => {
                self.navigate(page, w, cx);
                let d = &self.session.read(cx).d;
                let key = match key {
                    "重新加载" => "配置目录",
                    "导出设置" => "导出完整配置",
                    "问题反馈" => "当前版本",
                    "赞助" => "自愿赞赏",
                    "启动方式" if !d.startup_enabled || d.store => "开机自启动",
                    "下载线路" | "启动时自动检查" | "定时检查频率" | "更新就绪弹窗通知"
                        if d.store || d.update_view.store =>
                    {
                        "检查更新"
                    }
                    "实时折射" | "精确折射"
                        if d.values.appearance.background_style
                            != dock_core::models::BackgroundStyle::LiquidGlass =>
                    {
                        "背景材质"
                    }
                    "精确折射" if !d.values.appearance.liquid_window_refraction => "实时折射",
                    "隐藏时机" | "收起延迟" if !d.values.behavior.auto_hide => {
                        "自动隐藏 Dock"
                    }
                    "全屏应用让步" if !crate::settings::show_yield(&d.values) => "Dock 层级",
                    "快捷键" if !d.values.behavior.toggle_hotkey.enabled => "呼出 / 隐藏 Dock",
                    _ if page == Page::Motion
                        && !d.values.motion.enabled
                        && key != "复制动画配置"
                        && key != "跟随系统减少动态效果" =>
                    {
                        "启用动效"
                    }
                    _ => key,
                };
                self.target = Some(key);
                self.target_pending = true;
                if page == Page::Licenses {
                    self.tab = usize::from(key == "字体授权");
                }
                if page == Page::Motion {
                    self.advanced = true
                }
                cx.spawn(async move |weak, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1900))
                        .await;
                    let _ = weak.update(cx, |p, cx| {
                        if p.target == Some(key) {
                            p.target = None;
                            p.target_pending = false;
                            cx.notify()
                        }
                    });
                })
                .detach();
            }
            Action::Confirm(title, detail, cmd) => {
                self.confirm = Some((title, detail, cmd));
                self.motion.restart(Track::Popup);
                w.focus(&self.focus, cx)
            }
            Action::Accept => {
                if let Some((_, _, command)) = self.confirm.take() {
                    self.session.read(cx).send(command);
                    w.focus(&self.focus, cx)
                }
            }
            Action::Back | Action::NavigateBack => {
                let navigate = matches!(action, Action::NavigateBack);
                if navigate && !self.can_go_back(cx) {
                    return;
                }
                self.end_drag();
                if self.menu.take().is_some() || self.confirm.take().is_some() {
                    w.focus(&self.focus, cx)
                } else if self.recording.is_some() {
                    self.cancel_recording(cx)
                } else if !self.input.read(cx).text.is_empty() || self.nav_search {
                    self.clear(w, cx)
                } else if self.picker.take().is_some() {
                    self.reset_images();
                    self.clear(w, cx);
                    self.scroll = ScrollHandle::new()
                } else if navigate {
                    if let Some(visit) = self.history.back(self.page) {
                        self.show_visit(visit, w, cx);
                    }
                } else if self.page != self.page.parent() {
                    self.navigate(self.page.parent(), w, cx)
                } else {
                    w.remove_window()
                }
            }
            Action::Close => w.remove_window(),
            Action::Search => {
                self.nav_search = true;
                self.start_search();
                self.search_index = 0;
                let focus = self.input.read(cx).focus.clone();
                w.focus(&focus, cx)
            }
            Action::Clear => self.clear(w, cx),
            Action::Menu(menu) => {
                self.motion.restart(Track::Popup);
                self.list_scroll = ScrollHandle::new();
                self.list_scroll.scroll_to_item(menu.cursor);
                self.menu = Some(*menu);
                w.focus(&self.focus, cx)
            }
            Action::Advanced => self.advanced = !self.advanced,
            Action::Record => self.record(cx),
            Action::Filter(i) => {
                self.end_drag();
                self.filter = i;
                self.scroll = ScrollHandle::new();
                self.grid_page = 0;
            }
            Action::Tab(i) => {
                self.end_drag();
                self.tab = i;
                self.filter = 0;
                self.grid_page = 0;
                self.clear(w, cx);
                self.scroll = ScrollHandle::new();
                self.reset_images()
            }
            Action::SelectFont(id) => {
                if !self.selected.remove(&id) {
                    self.selected.insert(id);
                }
            }
            Action::ClearFonts => self.selected.clear(),
            Action::ChooseIcon(id, name) => self.choose(id, name, w, cx),
            Action::LeavePicker => {
                self.picker = None;
                self.reset_images();
                self.clear(w, cx);
                self.scroll = ScrollHandle::new()
            }
            Action::GridPage(page) => {
                self.grid_page = page;
                self.scroll = ScrollHandle::new();
                self.reset_images()
            }
            Action::SetIcon(rel_path) => {
                if let Some(pick) = self.picker.take() {
                    self.session.read(cx).send(Cmd::SetItemPackIcon {
                        item_id: pick.id,
                        pack_id: pick.pack,
                        rel_path,
                    });
                    self.reset_images();
                    self.clear(w, cx);
                    self.scroll = ScrollHandle::new()
                }
            }
            Action::Announcement(cmd) => {
                self.session.read(cx).send(cmd);
                w.remove_window()
            }
            Action::Copy(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.session
                    .update(cx, |s, cx| s.message("已复制".into(), false, cx))
            }
        }
        cx.notify();
    }
    pub fn scroll_to(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some((top, height, travel)) = scroll_thumb(&self.scroll) else {
            return;
        };
        let grab = *self.scroll_grab.get_or_insert_with(|| {
            if y >= top && y <= top + height {
                y - top
            } else {
                height * 0.5
            }
        });
        let fraction =
            (f32::from(y - self.scroll.bounds().top() - grab) / f32::from(travel)).clamp(0., 1.);
        self.scroll
            .set_offset(point(px(0.), -self.scroll.max_offset().y * fraction));
        cx.notify();
    }
    pub fn end_drag(&mut self) {
        self.press = None;
        self.button_down = None;
        self.switch_drag = None;
        self.tab_drag = None;
        self.drag = None;
        self.scroll_grab = None;
    }
    pub fn seek(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some(drag) = &mut self.drag
            && let Some(value) = drag.update(x)
        {
            let s = drag.slider;
            if (s.value(&self.session.read(cx).d.values) - value).abs() > 0.0001 {
                self.session
                    .update(cx, |state, cx| state.edit(Edit::Number(s, value), cx))
            }
            // Even a sub-step move changes the visible fill and lens.
            cx.notify();
        }
    }
    /// Capture before the search field or a focused slider can consume Left.
    pub fn capture_navigation_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind == Kind::Settings
            && e.keystroke.key == "left"
            && e.keystroke.modifiers == Modifiers::alt()
            && self.input.read(cx).marked.is_none()
        {
            self.act(Action::NavigateBack, w, cx);
            cx.stop_propagation();
        }
    }

    pub fn keys(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = e.keystroke.key.as_str();
        if self.input.read(cx).marked.is_some() {
            return;
        }
        let modifiers = e.keystroke.modifiers;
        if key == "escape" && (self.press.is_some() || self.button_down.is_some()) {
            self.end_drag();
            cx.notify();
        } else if key == "escape" {
            self.act(Action::Back, w, cx)
        } else if self.recording.is_some() {
            return;
        } else if let Some(menu) = &mut self.menu {
            match key {
                "up" | "down" | "home" | "end" => {
                    self.wheel = None;
                    let end = menu.options.len().saturating_sub(1);
                    menu.cursor = match key {
                        "up" => menu.cursor.saturating_sub(1),
                        "down" => (menu.cursor + 1).min(end),
                        "home" => 0,
                        _ => end,
                    };
                    self.list_scroll.scroll_to_item(menu.cursor);
                    cx.notify()
                }
                "enter" | "space" => {
                    if let Some((_, a)) = menu.options.get(menu.cursor) {
                        let a = a.clone();
                        self.act(a, w, cx)
                    }
                }
                _ => {}
            }
        } else if key == "tab" {
            if modifiers.shift {
                w.focus_prev(cx)
            } else {
                w.focus_next(cx)
            }
        } else if self.confirm.is_some() {
            return;
        } else if key == "k"
            && modifiers.control
            && matches!(self.kind, Kind::Settings | Kind::Icons | Kind::Fonts)
        {
            self.act(Action::Search, w, cx)
        } else if matches!(key, "enter" | "down" | "up")
            && self.kind == Kind::Settings
            && self.input.read(cx).focus.is_focused(w)
        {
            if key == "enter" {
                if let Some(&(page, title)) = self.search_results.get(self.search_index) {
                    self.act(Action::Locate(page, title), w, cx)
                }
            } else if !self.search_results.is_empty() {
                self.stop_wheel();
                self.search_index = if key == "up" {
                    self.search_index.saturating_sub(1)
                } else {
                    (self.search_index + 1).min(self.search_results.len() - 1)
                };
                let top = px(86. + 52. * self.search_index as f32);
                let visible = self.scroll.bounds().size.height;
                let y = (-self.scroll.offset().y)
                    .min(top)
                    .max(top + px(54.) - visible);
                self.scroll
                    .set_offset(point(px(0.), -y.min(self.scroll.max_offset().y)));
                cx.notify();
            }
        } else if matches!(key, "pagedown" | "pageup") {
            self.stop_wheel();
            let delta =
                self.scroll.bounds().size.height * if key == "pageup" { 0.85 } else { -0.85 };
            let y = (self.scroll.offset().y + delta).clamp(-self.scroll.max_offset().y, px(0.));
            self.scroll.set_offset(point(px(0.), y));
            cx.notify()
        } else {
            return;
        }
        cx.stop_propagation();
    }
}

/// Derive the painted handle and hit testing from the same GPUI scroll geometry.
pub fn scroll_thumb(scroll: &ScrollHandle) -> Option<(Pixels, Pixels, Pixels)> {
    let rect = scroll.bounds();
    let viewport = rect.size.height;
    let max = scroll.max_offset().y;
    if max <= px(0.) || viewport <= px(32.) {
        return None;
    }
    let height = (viewport * (f32::from(viewport) / f32::from(viewport + max))).max(px(32.));
    let travel = viewport - height;
    if travel <= px(0.) {
        return None;
    }
    let top = rect.top() + travel * (-f32::from(scroll.offset().y) / f32::from(max)).clamp(0., 1.);
    Some((top, height, travel))
}
impl Render for Panel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.session.read(cx).theme();
        self.chrome.sync(w, t.dark);
        #[cfg(any(all(debug_assertions, feature = "capture"), feature = "preview", test))]
        if let Some(dt) = self.preview_dt {
            self.motion.begin_step(true, dt);
            self.advance_wheel(true);
            let result = Ui::new(self, w, cx).render();
            self.motion.pending();
            return result;
        }
        let animating = self.session.read(cx).animating();
        self.motion.begin(animating);
        self.advance_wheel(animating);
        let result = Ui::new(self, w, cx).render();
        self.motion.finish_with_pending(w, self.wheel.is_some());
        self.thumbnails(cx);
        result
    }
}
