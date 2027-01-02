//! The only required choice for a fresh installation is its Windows scope.
use super::*;
use crate::{InstallOptions, check_destination};
use dock_ui::{
    chrome::hwnd,
    input::{Edited, TextInput},
    motion::Track,
    theme::{EXPAND, ROW_RADIUS, SECTION},
};
use std::path::PathBuf;

const INSTALL_COLUMN: f32 = 304.;
const PATH_HEIGHT: f32 = 42.;

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Scope(InstallScope),
    Reselect,
    ToggleAgreement,
    Location,
    Browse,
    DefaultLocation,
    Submit,
    Launch,
    Read(Document),
    Back,
}

#[derive(Clone, Copy)]
pub(super) enum Document {
    Terms,
    Privacy,
    License,
}

#[derive(Default)]
pub(super) struct Plan {
    scope: Option<InstallScope>,
    path: PathBuf,
    default_path: PathBuf,
    validation: Option<Task<()>>,
    custom: bool,
    pub(super) expanded: bool,
    declined: bool,
    generation: u64,
    check: Option<Result<String, String>>,
    pub(super) document: Option<Document>,
    pub(super) same_version: bool,
}

fn install_folder(parent: PathBuf) -> PathBuf {
    if parent
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case(engine::PRODUCT))
    {
        parent
    } else {
        parent.join(engine::PRODUCT)
    }
}

impl Plan {
    pub(super) fn stage(&self) -> Stage {
        if self.document.is_some() {
            Stage::Document
        } else if self.scope.is_some() {
            Stage::Ready
        } else {
            Stage::Scope
        }
    }

    fn change_location(&mut self, scope: InstallScope, custom: Option<PathBuf>) {
        self.scope = Some(scope);
        self.default_path = engine::default_install_directory(scope).unwrap_or_default();
        let path = custom.unwrap_or_else(|| self.default_path.clone());
        self.replace_path(path);
        if self.path.as_os_str().is_empty() {
            self.expanded = true;
            self.check = Some(Err("无法获取默认目录，请选择其他安装位置。".into()));
        }
    }

    fn replace_path(&mut self, path: PathBuf) {
        self.custom = path.as_os_str() != self.default_path.as_os_str();
        self.path = path;
        self.generation += 1;
        self.validation = None;
        self.check = None;
    }

    fn typed_path(&mut self, value: &str) {
        // Explorer's Copy as path includes quotes. Typed paths denote the exact
        // destination, while Browse explicitly selects a parent directory.
        let path = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        self.replace_path(PathBuf::from(path));
        if path.is_empty() {
            self.check = Some(Err("请输入安装路径".into()));
        }
    }

    fn options(&self, session: &Session) -> Option<InstallOptions> {
        let update = session.mode == "update";
        let (scope, install_directory) = if update {
            let record = session.existing.as_ref()?;
            (record.scope, record.install_directory.clone())
        } else {
            (self.scope?, self.path.clone())
        };
        Some(InstallOptions {
            scope,
            install_directory,
            update,
            create_desktop_shortcut: false,
            launch_after_install: update && session.auto_update,
        })
    }

    fn valid(&self) -> bool {
        !self.declined && matches!(self.check, Some(Ok(_)))
    }

    fn reselect(&mut self) {
        self.scope = None;
        self.custom = false;
        self.expanded = false;
        self.path.clear();
        self.default_path.clear();
        self.validation = None;
        self.check = None;
        self.generation += 1;
    }

    fn checked(&mut self, generation: u64, result: Result<String, String>) -> bool {
        if self.generation != generation {
            return false;
        }
        if result.is_err() {
            self.expanded = true;
        }
        self.check = Some(result);
        true
    }
}

impl Wizard {
    pub(super) fn create_path_input(w: &mut Window, cx: &mut Context<Self>) -> Entity<TextInput> {
        let input = cx.new(|cx| TextInput::new("输入安装路径", cx));
        cx.subscribe(&input, |s, field, _: &Edited, cx| {
            if s.session.mode != "install" || s.step != Step::Ready || s.plan.scope.is_none() {
                return;
            }
            let field = field.read(cx);
            s.plan.typed_path(&field.text);
            s.feedback.clear();
            if field.marked.is_none() {
                s.validate(true, cx);
            }
            cx.notify();
        })
        .detach();
        let focus = input.read(cx).focus.clone();
        cx.on_focus(&focus, w, |_, _, cx| cx.notify()).detach();
        cx.on_blur(&focus, w, |_, _, cx| cx.notify()).detach();
        input
    }

    fn set_location(
        &mut self,
        scope: InstallScope,
        custom: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.plan.change_location(scope, custom);
        self.path_input.update(cx, |field, cx| {
            field.set_text(self.plan.path.display().to_string(), w, cx)
        });
    }

    pub(super) fn back(&self) -> Option<Command> {
        (self.step == Step::Ready
            && self.session.mode == "install"
            && self.plan.document.is_none()
            && self.plan.scope.is_some())
        .then_some(Command::Setup(Edit::Reselect))
    }

    pub(super) fn prepare_update(&mut self, cx: &mut Context<Self>) {
        if let Some(record) = &self.session.existing {
            let eligibility = engine::update_eligibility(record);
            if !eligibility.allowed {
                self.plan.same_version = eligibility.same_version;
                self.step = Step::Blocked(eligibility.title);
                self.feedback = eligibility.message;
                return;
            }
            self.validate(false, cx);
        }
    }

    fn validate(&mut self, typing: bool, cx: &mut Context<Self>) {
        self.feedback.clear();
        let Some(options) = self.plan.options(&self.session) else {
            return;
        };
        if options.install_directory.as_os_str().is_empty() {
            return;
        }
        let generation = self.plan.generation;
        self.plan.validation = Some(cx.spawn(async move |weak, cx| {
            if typing {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(240))
                    .await;
            }
            let result = cx
                .background_spawn(async move {
                    if typing && engine::local_path(&options.install_directory).is_err() {
                        return Err("请输入本机磁盘上的完整文件夹路径".into());
                    }
                    check_destination(&options)
                })
                .await;
            let _ = weak.update(cx, |s, cx| {
                if !s.plan.checked(generation, result) {
                    return;
                }
                if s.session.auto_update && s.plan.valid() {
                    s.submit(cx);
                }
                cx.notify();
            });
        }));
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.step == Step::Ready
            && self.plan.valid()
            && self.plan.document.is_none()
            && let Some(options) = self.plan.options(&self.session)
        {
            self.start(Job::Install(options), cx);
        }
    }

    pub(super) fn edit(&mut self, edit: Edit, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(edit, Edit::Launch) && (self.step == Step::Done || self.plan.same_version) {
            match crate::launch_installed_app(&self.session) {
                Ok(()) => w.remove_window(),
                Err(e) => self.feedback = e,
            }
            return;
        }
        if self.step != Step::Ready {
            return;
        }
        if matches!(edit, Edit::Submit) {
            self.submit(cx);
            return;
        }
        if self.session.mode != "install" {
            return;
        }
        match edit {
            Edit::Reselect => {
                self.plan.reselect();
                self.feedback.clear();
                self.frame.reset_focus(w, cx);
            }
            Edit::ToggleAgreement => self.plan.declined = !self.plan.declined,
            Edit::Read(doc) => self.plan.document = Some(doc),
            Edit::Back => self.plan.document = None,
            Edit::Scope(scope) if self.plan.scope.is_none() => {
                self.frame.reset_focus(w, cx);
                self.set_location(scope, None, w, cx);
                self.validate(false, cx);
            }
            Edit::Location => {
                self.plan.expanded = !self.plan.expanded;
                if !self.plan.expanded && self.path_input.read(cx).focus.is_focused(w) {
                    self.frame.reset_focus(w, cx);
                }
            }
            Edit::DefaultLocation | Edit::Browse => {
                let Some(scope) = self.plan.scope else { return };
                let custom = if matches!(edit, Edit::Browse) {
                    let path = engine::local_path(&self.plan.path)
                        .unwrap_or_else(|_| self.plan.default_path.clone());
                    let initial = path
                        .parent()
                        .and_then(|p| p.ancestors().find(|p| p.is_dir()));
                    match dock_platform_windows::pick_folder(
                        hwnd(w),
                        "选择安装位置，将在所选目录中创建 Glide-Dock 文件夹",
                        initial,
                    ) {
                        Ok(Some(dir)) => Some(install_folder(dir)),
                        Ok(None) => return,
                        Err(e) => {
                            self.feedback = e;
                            return;
                        }
                    }
                } else {
                    None
                };
                self.set_location(scope, custom, w, cx);
                self.validate(false, cx);
            }
            _ => {}
        }
    }

    pub(super) fn installation(&self, t: Theme, w: &Window, cx: &Context<Self>) -> Div {
        if let Some(doc) = self.plan.document {
            return article(&self.frame, doc, t, cx);
        }
        if self.session.mode == "update" {
            let version = self
                .session
                .existing
                .as_ref()
                .and_then(|r| r.version.as_deref())
                .unwrap_or_default();
            return self
                .centered()
                .child(self.heading(
                    t,
                    "更新 Glide-Dock",
                    format!(
                        "{}  →  {}    ·    保留设置和 Dock 条目",
                        version.trim_start_matches('v'),
                        env!("CARGO_PKG_VERSION")
                    ),
                ))
                .child(self.path(t))
                .when_some(self.check_error(), |d, msg| {
                    d.child(text(msg, DETAIL, t.danger).mt(px(space::MD)))
                })
                .child(self.warning(t))
                .child(
                    self.pair(
                        t,
                        cx,
                        Command::Close,
                        self.frame.action(
                            cx,
                            t,
                            "立即更新",
                            Primary,
                            Command::Setup(Edit::Submit),
                            self.plan.valid(),
                        ),
                    )
                    .mt(px(space::ACTIONS)),
                );
        }
        let Some(scope) = self.plan.scope else {
            return self.choose_scope(t, cx);
        };
        let short = self.frame.short;
        let open = self
            .frame
            .motion
            .flag(Track::Fold, self.plan.expanded, EXPAND);
        let requirements = "Windows 10 1809 及以上版本  ·  64 位";
        let install = self
            .frame
            .action(
                cx,
                t,
                "一键安装",
                Primary,
                Command::Setup(Edit::Submit),
                self.plan.valid(),
            )
            .w_full()
            .h(px(if short { space::PAGE } else { SETUP_ACTION }))
            .text_size(px(SUBTITLE))
            .when(self.plan.valid() && !t.dark, |d| {
                d.shadow(vec![
                    BoxShadow::new(px(0.), px(3.), t.accent.opacity(0.16))
                        .blur_radius(px(8.))
                        .spread_radius(px(-2.)),
                ])
            });
        self.centered()
            .child(self.identity(t, requirements))
            .child(
                column()
                    .max_w(px(INSTALL_COLUMN))
                    .items_center()
                    .mt(px(if short { space::MD } else { space::ACTIONS }))
                    .child(install)
                    .child(
                        self.agreement(t, cx)
                            .mt(px(if short { space::XS } else { space::MD })),
                    )
                    .child(self.location(scope, t, w, cx, open).mt(px(if short {
                        space::XS
                    } else {
                        space::SM
                    }))),
            )
            .when(!self.feedback.is_empty(), |d| d.child(self.warning(t)))
    }

    fn identity(&self, t: Theme, subtitle: &'static str) -> Div {
        let short = self.frame.short;
        let edge = if short { 56. } else { 86. };
        column()
            .items_center()
            .text_center()
            .child(self.frame.brand_tile(t, edge))
            .child(
                text(
                    "Glide-Dock",
                    if short { COMPACT_TITLE } else { TITLE },
                    t.fg,
                )
                .id("package")
                .role(Role::Heading)
                .font_weight(FontWeight::SEMIBOLD)
                .mt(px(if short { space::SM } else { space::MD })),
            )
            .child(text(subtitle, DETAIL, t.muted).mt(px(space::XS)))
    }

    fn choose_scope(&self, t: Theme, cx: &Context<Self>) -> Div {
        let mut choices = row().w_full().max_w(px(400.)).gap(px(space::MD));
        for (scope, name, desc, icon) in [
            (
                InstallScope::CurrentUser,
                "仅为我安装",
                "仅当前账户可用",
                "account",
            ),
            (
                InstallScope::AllUsers,
                "为所有用户安装",
                "需要管理员权限",
                "computer",
            ),
        ] {
            choices = choices.child(
                self.frame
                    .button(
                        cx,
                        Theme {
                            hover: t.selected,
                            ..t
                        },
                        name,
                        Plain,
                        Command::Setup(Edit::Scope(scope)),
                        true,
                    )
                    .aria_description(desc)
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(px(space::XS))
                    .rounded(px(ROW_RADIUS))
                    .py(px(if self.frame.short {
                        space::MD
                    } else {
                        space::LG
                    }))
                    .px(px(space::SM))
                    .child(glyph(icon, 22., t.accent))
                    .child(
                        text(name, BODY, t.fg)
                            .mt(px(space::XS))
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(text(desc, DETAIL, t.muted).font_weight(FontWeight::NORMAL)),
            );
        }
        column()
            .items_center()
            .child(self.identity(t, "选择安装方式"))
            .child(choices.mt(px(if self.frame.short {
                space::LG
            } else {
                space::ACTIONS
            })))
            .child(
                row()
                    .mt(px(space::LG))
                    .justify_center()
                    .gap(px(space::XS))
                    .child(text(
                        concat!("v", env!("CARGO_PKG_VERSION")),
                        DETAIL,
                        t.muted,
                    ))
                    .child(text("·", DETAIL, t.muted))
                    .child(
                        self.frame
                            .button(
                                cx,
                                t,
                                "开源许可",
                                Quiet,
                                Command::Setup(Edit::Read(Document::License)),
                                true,
                            )
                            .px(px(space::XS))
                            .h(px(25.))
                            .child(
                                text("开源许可", DETAIL, t.muted).font_weight(FontWeight::NORMAL),
                            ),
                    ),
            )
    }

    fn agreement(&self, t: Theme, cx: &Context<Self>) -> Div {
        let checked = !self.plan.declined;
        let tick = self.frame.check(t, "terms", checked, 16.);
        let consent = "我已阅读并同意";
        let checkbox = self
            .frame
            .button(
                cx,
                t,
                consent,
                Quiet,
                Command::Setup(Edit::ToggleAgreement),
                true,
            )
            .role(Role::CheckBox)
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .gap(px(space::SM))
            .h(px(26.))
            .px(px(space::XXS))
            .child(tick)
            .child(text(consent, DETAIL, t.muted).font_weight(FontWeight::NORMAL));
        let link = |title, doc| {
            self.frame
                .button(cx, t, title, Quiet, Command::Setup(Edit::Read(doc)), true)
                .h(px(26.))
                .child(text(title, DETAIL, t.accent).font_weight(FontWeight::NORMAL))
        };
        row()
            .justify_center()
            .w_full()
            .flex_wrap()
            .gap(px(space::INLINE))
            .child(checkbox)
            .child(link("《用户协议》", Document::Terms))
            .child(text("和", DETAIL, t.muted))
            .child(link("《隐私政策》", Document::Privacy))
    }

    fn check_error(&self) -> Option<String> {
        self.plan.check.as_ref()?.as_ref().err().cloned()
    }

    fn location(
        &self,
        scope: InstallScope,
        t: Theme,
        w: &Window,
        cx: &Context<Self>,
        open: f32,
    ) -> Div {
        let expanded = self.plan.expanded;
        let name = "安装位置";
        let scope_label = match scope {
            InstallScope::CurrentUser => "仅为我安装",
            InstallScope::AllUsers => "为所有用户安装",
        };
        let toggle = self
            .frame
            .button(cx, t, name, Quiet, Command::Setup(Edit::Location), true)
            .aria_description(scope_label)
            .aria_expanded(expanded)
            .px(px(space::SM))
            .h(px(28.))
            .gap(px(space::XS))
            .child(text(name, SECTION, t.muted).font_weight(FontWeight::SEMIBOLD))
            .child(glyph(if expanded { "up" } else { "down" }, 14., t.muted));
        let rule = || div().flex_1().h(px(1.)).bg(t.line).opacity(open);
        let mut section = column()
            .gap(px(if self.frame.short {
                space::XS * open
            } else {
                space::SM * open
            }))
            .child(
                row()
                    .w_full()
                    .gap(px(space::XS))
                    .child(rule())
                    .child(toggle)
                    .child(rule()),
            );
        if expanded || open > 0. {
            let focus = self.path_input.read(cx).focus.clone();
            let focused = focus.is_focused(w);
            let invalid = matches!(self.plan.check, Some(Err(_)));
            let border = if invalid {
                t.danger
            } else if focused {
                t.accent
            } else {
                t.control_edge()
            };
            let browse = self
                .frame
                .button(
                    cx,
                    Theme {
                        hover: t.selected,
                        ..t
                    },
                    "浏览",
                    Quiet,
                    Command::Setup(Edit::Browse),
                    expanded,
                )
                .aria_description("选择上级文件夹，安装程序会自动补上 Glide-Dock")
                .h(px(30.))
                .px(px(space::SM))
                .child(text("浏览", CONTROL_TEXT, t.accent));
            let picker = row()
                .w_full()
                .h(px(if self.frame.short {
                    PATH_HEIGHT - space::XS
                } else {
                    PATH_HEIGHT
                }))
                .pl(px(space::MD))
                .pr(px(space::XS))
                .gap(px(space::SM))
                .rounded(px(ROW_RADIUS))
                .border_1()
                .border_color(border)
                .bg(t.surface)
                .when(focused, |d| {
                    d.shadow(vec![
                        BoxShadow::new(px(0.), px(0.), border.opacity(0.10)).spread_radius(px(3.)),
                    ])
                })
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .cursor_text()
                        .on_mouse_down(MouseButton::Left, move |_, w, cx| w.focus(&focus, cx))
                        .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                            if matches!(e.keystroke.key.as_str(), "escape" | "enter") {
                                if s.path_input.read(cx).marked.is_none() {
                                    s.frame.reset_focus(w, cx);
                                }
                                cx.stop_propagation();
                            }
                        }))
                        .child(glyph(
                            "folder",
                            17.,
                            if focused { t.accent } else { t.muted },
                        ))
                        .child(self.path_input.clone()),
                )
                .child(div().h(px(16.)).w(px(1.)).bg(t.line).flex_shrink_0())
                .child(browse);
            let (message, color) = match &self.plan.check {
                None => ("正在检查安装位置…", t.muted),
                Some(Ok(capacity)) => (capacity.as_str(), t.muted),
                Some(Err(e)) => (e.as_str(), t.danger),
            };
            let status = row()
                .w_full()
                .min_h(px(24.))
                .justify_center()
                .child(
                    text(message.to_owned(), DETAIL, color)
                        .min_w_0()
                        .when(self.plan.custom, |d| d.flex_1().text_left()),
                )
                .when(self.plan.custom, |r| {
                    r.child(
                        self.frame
                            .button(
                                cx,
                                t,
                                "恢复默认",
                                Quiet,
                                Command::Setup(Edit::DefaultLocation),
                                expanded,
                            )
                            .h(px(24.))
                            .px(px(space::XS))
                            .child(text("恢复默认", DETAIL, t.accent)),
                    )
                });
            let details = column().gap(px(space::XS)).child(picker).child(status);
            section = section.child(self.frame.motion.fold(details, open));
        } else if let Some(error) = self.check_error() {
            section = section.child(text(error, DETAIL, t.danger));
        }
        section
    }
}

fn article(frame: &Frame, doc: Document, t: Theme, cx: &Context<Wizard>) -> Div {
    let (title, source) = match doc {
        Document::Terms => ("用户协议", include_str!("../../../docs/USER_AGREEMENT.md")),
        Document::Privacy => ("隐私政策", include_str!("../../../docs/PRIVACY_POLICY.md")),
        Document::License => (
            "开源许可",
            concat!(
                "# MIT License\n",
                include_str!("../../../LICENSE-MIT"),
                "\n# Apache License 2.0\n",
                include_str!("../../../LICENSE-APACHE")
            ),
        ),
    };
    let mut body = column().gap(px(space::SM));
    for line in source
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "---")
    {
        let heading = line.starts_with('#');
        let line = line
            .trim_start_matches('#')
            .trim_start_matches("> ")
            .trim_start();
        let line = if matches!(doc, Document::License) {
            line.to_owned()
        } else {
            line.replace("**", "").replace('`', "")
        };
        body = body.child(
            text(line, if heading { SUBTITLE } else { CONTROL_TEXT }, t.fg).when(heading, |d| {
                d.mt(px(space::SM)).font_weight(FontWeight::SEMIBOLD)
            }),
        );
    }
    column()
        .gap(px(space::MD))
        .child(
            row().child(
                frame
                    .button(cx, t, "返回安装", Quiet, Command::Setup(Edit::Back), true)
                    .px(px(space::SM))
                    .h(px(32.))
                    .child(glyph("back", 16., t.fg))
                    .child("返回安装"),
            ),
        )
        .child(div().id(title).overflow_y_scroll().h(px(310.)).child(body))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
