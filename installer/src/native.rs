//! Setup, in-place updates and uninstall share one small GPUI window.
mod geometry;
#[cfg(not(glide_uninstaller))]
mod install;
mod monitor;

use crate::{InstallScope, Session, engine};
use dock_ui::{
    assets::glyph,
    setup::{self, Frame, Screen, Stage, column, row, text},
    theme::{
        BODY, ButtonStyle::*, COMPACT_TITLE, CONTROL_TEXT, DETAIL, SETUP_ACTION, SUBTITLE, TITLE,
        Theme, space,
    },
};
use gpui::{prelude::*, *};
use monitor::{Event, Job};
use std::sync::Arc;

#[derive(Debug, PartialEq)]
enum Step {
    Ready,
    ConfirmRemoval,
    Working(u8, String),
    Done,
    Blocked(&'static str),
}

#[derive(Clone, Copy)]
enum Command {
    Close,
    ToggleData,
    AskRemove,
    CancelRemoval,
    Remove,
    #[cfg(not(glide_uninstaller))]
    Setup(install::Edit),
}

struct Wizard {
    frame: Frame,
    window_size: geometry::WindowSize,
    #[cfg(all(test, not(glide_uninstaller)))]
    dark: Option<bool>,
    session: Arc<Session>,
    step: Step,
    delete_data: bool,
    feedback: String,
    #[cfg(not(glide_uninstaller))]
    plan: install::Plan,
    #[cfg(not(glide_uninstaller))]
    path_input: Entity<dock_ui::input::TextInput>,
}

pub fn run(session: Session) -> Result<(), String> {
    let title = match session.mode {
        "uninstall" => "卸载 Glide-Dock",
        "update" => "更新 Glide-Dock",
        _ => "安装 Glide-Dock",
    };
    let height = if session.mode == "install" {
        470.
    } else {
        382.
    };
    setup::run(title, height, move |w, cx| Wizard::new(session, w, cx))
}

impl Wizard {
    fn new(session: Session, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut wizard = Self {
            frame: Frame::new(w, cx),
            window_size: geometry::WindowSize::default(),
            #[cfg(all(test, not(glide_uninstaller)))]
            dark: None,
            session: Arc::new(session),
            step: Step::Ready,
            feedback: String::new(),
            delete_data: false,
            #[cfg(not(glide_uninstaller))]
            plan: install::Plan::default(),
            #[cfg(not(glide_uninstaller))]
            path_input: Self::create_path_input(w, cx),
        };
        if let Err(message) = engine::check_environment(wizard.removing()) {
            wizard.step = Step::Blocked("无法继续");
            wizard.feedback = message;
            return wizard;
        }
        #[cfg(not(glide_uninstaller))]
        if wizard.session.mode == "update" {
            wizard.prepare_update(cx);
        }
        wizard
    }

    fn removing(&self) -> bool {
        self.session.mode == "uninstall"
    }

    fn start(&mut self, job: Job, cx: &mut Context<Self>) {
        let ready = match job {
            Job::Uninstall { .. } => self.removing() && self.step == Step::ConfirmRemoval,
            #[cfg(not(glide_uninstaller))]
            Job::Install(_) => !self.removing() && self.step == Step::Ready,
        };
        if !ready {
            return;
        }
        self.feedback.clear();
        self.step = Step::Working(0, "正在准备…".into());
        let session = self.session.clone();
        let (tx, rx) = async_channel::bounded(4);
        let worker = std::thread::Builder::new()
            .name("glide-setup-monitor".into())
            .spawn(move || {
                let result = monitor::watch(&session, job, &tx);
                let _ = tx.send_blocking(result);
            });
        if let Err(e) = worker {
            self.feedback = format!("无法开始操作：{e}");
            self.step = Step::Ready;
            return;
        }
        cx.spawn(async move |weak, cx| {
            loop {
                let event = rx.recv().await.unwrap_or_else(|_| {
                    Event::Interrupted("进度监测已中断，请等待后台操作结束后重试。".into())
                });
                let terminal = !matches!(event, Event::Running(..));
                let updated = weak.update(cx, |s, cx| {
                    s.receive(event);
                    if s.session.auto_update && s.step == Step::Done && s.feedback.is_empty() {
                        cx.quit();
                    } else {
                        cx.notify();
                    }
                });
                if terminal || updated.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn receive(&mut self, event: Event) {
        self.step = match event {
            Event::Running(n, message) => Step::Working(n, message),
            Event::Done(warnings) => {
                self.feedback = warnings.join("\n");
                Step::Done
            }
            Event::Failed(detail) => {
                self.feedback = detail;
                Step::Ready
            }
            Event::Interrupted(detail) => {
                self.feedback = detail;
                Step::Blocked("无法确认操作状态")
            }
        };
    }

    fn centered(&self) -> Div {
        column().items_center().text_center()
    }

    fn heading(&self, t: Theme, title: &'static str, detail: impl Into<SharedString>) -> Div {
        let complete = self.step == Step::Done;
        let edge = if matches!(self.step, Step::Working(..) | Step::Done) {
            72.
        } else {
            64.
        };
        let mark = div()
            .size(px(edge))
            .relative()
            .child(self.frame.brand_tile(t, edge))
            .when(complete, |d| {
                d.child(
                    row()
                        .absolute()
                        .bottom(px(-3.))
                        .right(px(-3.))
                        .size(px(24.))
                        .justify_center()
                        .rounded_full()
                        .bg(t.canvas)
                        .child(
                            row()
                                .size(px(20.))
                                .justify_center()
                                .rounded_full()
                                .bg(t.good)
                                .child(glyph("tick", 14., t.on_accent)),
                        ),
                )
            });
        self.centered()
            .child(mark)
            .child(
                text(
                    title,
                    if self.frame.compact {
                        COMPACT_TITLE
                    } else {
                        TITLE
                    },
                    t.fg,
                )
                .id("heading")
                .role(Role::Heading)
                .font_weight(FontWeight::SEMIBOLD)
                .mt(px(space::MD)),
            )
            .child(text(detail, DETAIL, t.muted).mt(px(space::XS)))
    }

    fn path(&self, t: Theme) -> Div {
        let Some(record) = self.session.existing.as_ref() else {
            return div().hidden();
        };
        let scope = match record.scope {
            InstallScope::CurrentUser => "当前用户",
            InstallScope::AllUsers => "所有用户",
        };
        let path = record.install_directory.display().to_string();
        row()
            .justify_center()
            .max_w_full()
            .mt(px(space::LG))
            .gap(px(space::SM))
            .child(glyph("folder", SUBTITLE, t.muted))
            .child(text(path, BODY, t.fg).min_w_0())
            .child(text(format!("·  {scope}"), CONTROL_TEXT, t.muted).flex_shrink_0())
    }

    fn pair(&self, t: Theme, cx: &Context<Self>, cancel: Command, action: Stateful<Div>) -> Div {
        row()
            .justify_center()
            .w_full()
            .max_w(px(304.))
            .gap(px(space::MD))
            .child(
                self.frame
                    .action(cx, t, "取消", Plain, cancel, true)
                    .px(px(space::SM))
                    .flex_1()
                    .min_w_0(),
            )
            .child(action.flex_1().min_w_0().px(px(space::SM)))
    }

    fn removal(&self, t: Theme, cx: &Context<Self>) -> Div {
        let version = self
            .session
            .existing
            .as_ref()
            .and_then(|r| r.version.as_deref())
            .map_or_else(
                || "将移除程序文件和快捷方式".to_owned(),
                |v| format!("已安装版本 {}", v.trim_start_matches('v')),
            );
        let danger = t.destructive();
        let check = self.frame.check(danger, "delete", self.delete_data, 17.);
        let label = "同时删除我的设置、缓存和日志";
        let option = self
            .frame
            .button(
                cx,
                if self.delete_data { danger } else { t },
                label,
                Quiet,
                Command::ToggleData,
                true,
            )
            .role(Role::CheckBox)
            .aria_toggled(if self.delete_data {
                Toggled::True
            } else {
                Toggled::False
            })
            .px(px(space::MD))
            .min_h(px(36.))
            .max_w_full()
            .mt(px(space::MD))
            .child(check)
            .child(text(
                label,
                BODY,
                if self.delete_data { t.danger } else { t.fg },
            ));
        self.centered()
            .child(self.heading(t, "卸载 Glide-Dock", version))
            .child(self.path(t))
            .child(option)
            .child(self.warning(t))
            .child(
                self.pair(
                    t,
                    cx,
                    Command::Close,
                    self.frame
                        .action(cx, t, "卸载", Danger, Command::AskRemove, true),
                )
                .mt(px(space::ACTIONS)),
            )
    }

    fn confirm_removal(&self, t: Theme, cx: &Context<Self>) -> Div {
        let (note, label) = if self.delete_data {
            (
                "将移除程序，并永久删除当前账户的设置、缓存和日志。此操作无法撤销。",
                "卸载并删除数据",
            )
        } else {
            (
                "将移除程序、快捷方式和登录启动项。个人设置会保留，重新安装后可继续使用。",
                "确认卸载",
            )
        };
        let danger = t.destructive();
        self.centered()
            .child(self.heading(t, "确认卸载 Glide-Dock？", "卸载时会关闭正在运行的 Dock"))
            .child(
                text(note, BODY, if self.delete_data { t.danger } else { t.fg })
                    .max_w(px(352.))
                    .mt(px(space::LG)),
            )
            .child(
                self.pair(
                    t,
                    cx,
                    Command::CancelRemoval,
                    self.frame
                        .action(cx, danger, label, Primary, Command::Remove, true),
                )
                .mt(px(space::ACTIONS)),
            )
    }

    fn warning(&self, t: Theme) -> Div {
        if self.feedback.is_empty() {
            return div().hidden();
        }
        div().mt(px(space::MD)).max_w_full().child(
            text(self.feedback.clone(), DETAIL, t.danger)
                .id("feedback")
                .role(Role::Alert),
        )
    }

    // Reserve the same space for progress and its replacement controls so the
    // mark and title stay still when the worker finishes.
    fn result_slot(&self, content: Div) -> Div {
        let height = if self.removing() {
            SETUP_ACTION
        } else {
            SETUP_ACTION + space::XS + space::XXL
        };
        content
            .mt(px(space::ACTIONS))
            .min_h(px(height))
            .justify_center()
    }

    fn finish_actions(&self, t: Theme, cx: &Context<Self>) -> Div {
        let actions = self.centered();
        #[cfg(not(glide_uninstaller))]
        if !self.removing() && (self.step == Step::Done || self.plan.same_version) {
            return actions
                .child(
                    self.frame
                        .action(
                            cx,
                            t,
                            "启动 Glide-Dock",
                            Primary,
                            Command::Setup(install::Edit::Launch),
                            true,
                        )
                        .w(px(260.))
                        .max_w_full()
                        .text_size(px(SUBTITLE)),
                )
                .child(
                    self.frame
                        .action(cx, t, "关闭", Quiet, Command::Close, true)
                        .mt(px(space::XS))
                        .h(px(space::XXL))
                        .text_size(px(CONTROL_TEXT)),
                );
        }
        actions.child(
            self.frame
                .action(cx, t, "关闭", Primary, Command::Close, true)
                .w(px(210.))
                .max_w_full(),
        )
    }

    fn content(&self, t: Theme, _w: &Window, cx: &Context<Self>) -> Div {
        match &self.step {
            Step::Ready => {
                #[cfg(not(glide_uninstaller))]
                if !self.removing() {
                    return self.installation(t, _w, cx);
                }
                self.removal(t, cx)
            }
            Step::ConfirmRemoval => self.confirm_removal(t, cx),
            Step::Working(percent, detail) => {
                let title = match self.session.mode {
                    "update" => "正在更新 Glide-Dock",
                    "uninstall" => "正在卸载 Glide-Dock",
                    _ => "正在安装 Glide-Dock",
                };
                self.centered()
                    .child(self.heading(t, title, "完成前请保持此窗口打开"))
                    .child(
                        self.result_slot(
                            self.frame
                                .progress(t, *percent, detail.clone())
                                .max_w(px(336.))
                                .text_left(),
                        ),
                    )
            }
            Step::Done => {
                let (title, detail) = match self.session.mode {
                    "uninstall" => ("卸载完成", "已移除 Glide-Dock"),
                    "update" => ("更新完成", "已保留原有设置和 Dock 条目"),
                    _ => ("安装完成", "可以从开始菜单打开 Glide-Dock"),
                };
                self.centered()
                    .child(self.heading(t, title, detail))
                    .child(self.warning(t))
                    .child(self.result_slot(self.finish_actions(t, cx)))
            }
            Step::Blocked(title) => self
                .centered()
                .child(self.heading(t, title, "Glide-Dock"))
                .child(
                    text(self.feedback.clone(), BODY, t.fg)
                        .mt(px(space::LG))
                        .max_w(px(368.)),
                )
                .child(self.finish_actions(t, cx).mt(px(space::ACTIONS))),
        }
    }
}

impl Screen for Wizard {
    type Action = Command;
    fn frame(&self) -> &Frame {
        &self.frame
    }
    fn can_close(&self) -> bool {
        !matches!(self.step, Step::Working(..))
    }
    fn escape(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        #[cfg(not(glide_uninstaller))]
        if self.plan.document.take().is_some() {
            cx.notify();
            return;
        }
        #[cfg(not(glide_uninstaller))]
        if let Some(back) = self.back() {
            self.act(back, w, cx);
            return;
        }
        if self.step == Step::ConfirmRemoval {
            self.act(Command::CancelRemoval, w, cx)
        } else if self.can_close() {
            w.remove_window()
        }
    }

    fn act(&mut self, action: Command, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_close() {
            return;
        }
        match action {
            Command::Close => w.remove_window(),
            Command::ToggleData if self.removing() && self.step == Step::Ready => {
                self.delete_data = !self.delete_data
            }
            Command::AskRemove if self.removing() && self.step == Step::Ready => {
                self.step = Step::ConfirmRemoval
            }
            Command::CancelRemoval if self.step == Step::ConfirmRemoval => {
                self.delete_data = false;
                self.step = Step::Ready;
            }
            Command::Remove if self.step == Step::ConfirmRemoval => self.start(
                Job::Uninstall {
                    delete_data: self.delete_data,
                },
                cx,
            ),
            #[cfg(not(glide_uninstaller))]
            Command::Setup(edit) if !self.removing() => self.edit(edit, w, cx),
            _ => return,
        }
        cx.notify();
    }
}

impl Render for Wizard {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stage = match self.step {
            #[cfg(not(glide_uninstaller))]
            Step::Ready if self.session.mode == "install" => self.plan.stage(),
            Step::Ready => Stage::Ready,
            Step::ConfirmRemoval => Stage::Confirmation,
            Step::Working(..) => Stage::Progress,
            Step::Done => Stage::Complete,
            Step::Blocked(_) => Stage::Blocked,
        };
        let t = self.frame.begin(w, stage);
        let size = match stage {
            #[cfg(not(glide_uninstaller))]
            Stage::Ready if self.session.mode == "install" => {
                // Revealing the path should not also pull both side edges out.
                (500, if self.plan.expanded { 492 } else { 444 })
            }
            Stage::Scope => (548, 470),
            Stage::Document => (548, 500),
            // Preserve the same centered window all the way to the last action.
            Stage::Confirmation | Stage::Progress | Stage::Complete => (480, 352),
            Stage::Blocked => (480, 370),
            _ => (548, 382),
        };
        self.window_size.sync(size, &self.frame.motion, w, cx);
        #[cfg(all(test, not(glide_uninstaller)))]
        let t = self.dark.map_or(t, |dark| {
            Theme::new(dark, dock_core::theme::AccentColor::Blue)
        });
        #[cfg(not(glide_uninstaller))]
        let back = self.back();
        #[cfg(glide_uninstaller)]
        let back = None;
        let view = self
            .frame
            .shell(cx, t, self.can_close(), back, self.content(t, w, cx));
        self.frame.motion.finish(w);
        view
    }
}
