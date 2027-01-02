//! WebSetup downloads a verified Setup. Only Setup asks for the Windows scope.
use crate::downloader::{
    self, BootstrapConfig, PreparedRelease, WorkerEvent as Event, format_bytes,
};
use dock_core::ReleaseRouteMode as Route;
use dock_platform_windows::release::ReleaseSource;
use dock_ui::{
    setup::{self, Frame, Screen, Stage, column, row, text},
    theme::{BODY, ButtonStyle::*, DETAIL, SECTION, Theme, space},
};
use gpui::{prelude::*, *};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub fn run(config: BootstrapConfig, low_integrity: bool) -> Result<(), String> {
    setup::run("Glide-Dock 在线安装程序", 366., move |w, cx| {
        let mode = config.route_mode;
        let mut s = Download {
            frame: Frame::new(w, cx),
            config,
            phase: Event::Checking { mode },
            low_integrity,
            prepared: None,
            cancel: Arc::default(),
        };
        s.prepare(mode, cx);
        s
    })
}

#[derive(Clone, Copy)]
enum Command {
    Source(Route),
    Proceed,
    Cancel,
    Browser,
    Reveal,
}

struct Download {
    frame: Frame,
    config: BootstrapConfig,
    phase: Event,
    prepared: Option<Box<PreparedRelease>>,
    cancel: Arc<AtomicBool>,
    low_integrity: bool,
}

impl Drop for Download {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn failure(detail: String) -> Event {
    Event::Failed {
        title: "下载任务已中断".into(),
        detail,
        tag: None,
        failed_source: None,
        has_partial: false,
    }
}

fn interruptible(event: &Event) -> bool {
    matches!(event, Event::Checking { .. } | Event::Downloading { .. })
}

fn can_switch(event: &Event) -> bool {
    matches!(
        event,
        Event::Checking { .. }
            | Event::Prepared(_)
            | Event::Failed { .. }
            | Event::Cancelled { .. }
    )
}

impl Download {
    fn worker(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&AtomicBool, &mut dyn FnMut(Event)) + Send + 'static,
    ) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        let cancel = self.cancel.clone();
        let current = cancel.clone();
        let (tx, rx) = async_channel::bounded(12);
        if let Err(error) = std::thread::Builder::new()
            .name("glide-web-setup".into())
            .spawn(move || {
                job(&cancel, &mut |event| {
                    let _ = tx.send_blocking(event);
                });
            })
        {
            self.phase = failure(error.to_string());
            return;
        }
        cx.spawn(async move |weak, cx| {
            loop {
                let event = rx
                    .recv()
                    .await
                    .unwrap_or_else(|_| failure("没有收到下载结果，请重试。".into()));
                let last = matches!(
                    event,
                    Event::Prepared(_)
                        | Event::Downloaded { .. }
                        | Event::Launched
                        | Event::Cancelled { .. }
                        | Event::Failed { .. }
                );
                let received = weak.update(cx, |s, cx| {
                    // A mirror choice may supersede release discovery before it returns.
                    if !Arc::ptr_eq(&s.cancel, &current) {
                        return false;
                    }
                    if current.load(Ordering::Relaxed) && !matches!(event, Event::Cancelled { .. })
                    {
                        if last {
                            s.phase = Event::Cancelled {
                                tag: s.prepared.as_ref().map(|p| p.tag.clone()),
                                has_partial: false,
                            };
                            cx.notify();
                        }
                        return true;
                    }
                    match event {
                        Event::Launched => cx.quit(),
                        Event::Downloaded { tag, path } => {
                            if let Some(plan) = s.prepared.take() {
                                s.launch(tag, path, plan.expected_sha256, false, cx);
                            } else {
                                s.phase = failure("无法读取安装包校验信息。".into());
                            }
                        }
                        other => s.phase = other,
                    }
                    cx.notify();
                    true
                });
                if last || !matches!(received, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn prepare(&mut self, mode: Route, cx: &mut Context<Self>) {
        self.config.route_mode = mode;
        self.phase = Event::Checking { mode };
        self.prepared = None;
        let config = self.config.clone();
        self.worker(cx, move |cancel, emit| {
            downloader::prepare_release(&config, mode, cancel, emit)
        });
    }

    fn proceed(&mut self, cx: &mut Context<Self>) {
        let plan = match &self.phase {
            Event::Prepared(p) => p.clone(),
            Event::Cancelled { .. } | Event::Failed { .. } => {
                if let Some(p) = self.prepared.take() {
                    p
                } else {
                    self.prepare(self.config.route_mode, cx);
                    return;
                }
            }
            _ => return,
        };
        if plan.cached {
            self.launch(plan.tag, plan.final_path, plan.expected_sha256, true, cx);
            return;
        }
        self.phase = Event::Downloading {
            tag: plan.tag.clone(),
            source: plan.primary_source,
            received: 0,
            total: plan.installer_size,
            bytes_per_sec: 0,
            resumed: plan.has_partial,
        };
        self.prepared = Some(plan.clone());
        self.worker(cx, move |cancel, emit| {
            downloader::download_prepared(&plan, cancel, emit)
        });
    }

    fn launch(
        &mut self,
        tag: String,
        path: std::path::PathBuf,
        hash: String,
        cached: bool,
        cx: &mut Context<Self>,
    ) {
        self.phase = Event::Launching {
            tag: tag.clone(),
            cached,
        };
        let args = self.config.passthrough_args.clone();
        self.worker(cx, move |_, emit| {
            downloader::launch_verified_cache(tag, &path, &hash, &args, cached, emit)
        });
    }

    fn sources(&self, t: Theme, cx: &Context<Self>) -> Div {
        let mut choices = row().w_full().gap(px(space::SM));
        for (mode, name) in [
            (Route::Smart, "自动选择"),
            (Route::Cnb, "CNB"),
            (Route::Github, "GitHub"),
        ] {
            let active = self.config.route_mode == mode;
            choices = choices.child(
                self.frame
                    .action(
                        cx,
                        t,
                        name,
                        if active { Selected } else { Plain },
                        Command::Source(mode),
                        true,
                    )
                    .aria_selected(active)
                    .h(px(36.))
                    .px(px(space::SM))
                    .flex_1(),
            );
        }
        column()
            .gap(px(space::SM))
            .child(text("下载来源", SECTION, t.muted).font_weight(FontWeight::SEMIBOLD))
            .child(choices)
    }

    fn body(&self, t: Theme, cx: &Context<Self>) -> Div {
        let mut body = column().gap(px(space::ACTIONS));
        let heading = |title: &str, sub: String| self.frame.heading(t, title.to_owned(), sub);
        let primary = |label| {
            self.frame
                .action(cx, t, label, Primary, Command::Proceed, true)
                .flex_1()
        };
        let cancel = || {
            row().justify_end().child(self.frame.action(
                cx,
                t,
                if self.cancel.load(Ordering::Relaxed) {
                    "正在取消…"
                } else {
                    "取消"
                },
                Plain,
                Command::Cancel,
                !self.cancel.load(Ordering::Relaxed),
            ))
        };
        body = match &self.phase {
            Event::Checking { mode } => {
                let detail = match mode {
                    Route::Smart => "正在查找可用版本…",
                    Route::Cnb => "正在查询 CNB…",
                    Route::Github => "正在查询 GitHub…",
                };
                body.child(heading("下载 Glide-Dock", detail.into()))
                    .child(self.sources(t, cx))
                    .child(cancel())
            }
            Event::Prepared(p) => {
                let size = if p.installer_size > 0 {
                    format!("  ·  {}", format_bytes(p.installer_size))
                } else {
                    String::new()
                };
                let label = if p.cached {
                    "打开安装程序"
                } else if p.has_partial {
                    "继续下载"
                } else {
                    "下载并打开安装包"
                };
                let state = if p.cached {
                    "已验证本地安装包"
                } else if p.has_partial {
                    "可续传"
                } else {
                    p.primary_source.label()
                };
                body.child(heading(
                    "下载 Glide-Dock",
                    format!("{}{size}  ·  {state}", p.tag),
                ))
                .child(self.sources(t, cx))
                .child(
                    row()
                        .w_full()
                        .gap(px(space::MD))
                        .when(p.cached, |r| {
                            r.child(self.frame.action(
                                cx,
                                t,
                                "打开文件位置",
                                Plain,
                                Command::Reveal,
                                true,
                            ))
                        })
                        .child(primary(label)),
                )
            }
            Event::Downloading {
                tag,
                source,
                received,
                total,
                bytes_per_sec,
                resumed,
            } => {
                let resume = if *resumed { "  ·  续传" } else { "" };
                let speed = if *bytes_per_sec > 0 {
                    format!("  ·  {}/s", format_bytes(*bytes_per_sec))
                } else {
                    String::new()
                };
                let info = format!("{tag}  ·  {}{speed}{resume}", source.label());
                let sizes = format_bytes(*received);
                body = body.child(heading("正在下载 Glide-Dock", info));
                if *total > 0 {
                    let pct = (received.saturating_mul(100) / total).min(100) as u8;
                    body = body.child(self.frame.progress(
                        t,
                        pct,
                        format!("{sizes} / {}", format_bytes(*total)),
                    ));
                } else {
                    body = body.child(text(format!("已下载 {sizes}"), BODY, t.fg));
                }
                body.child(cancel())
            }
            Event::Verifying { tag } | Event::Downloaded { tag, .. } => {
                body.child(heading("正在校验安装包", tag.clone()))
            }
            Event::Launching { tag, cached } => {
                let note = if *cached {
                    "已校验本地安装包"
                } else {
                    "已完成下载和校验"
                };
                body.child(heading("正在打开安装程序", format!("{tag}  ·  {note}")))
            }
            Event::Launched => body,
            Event::Cancelled { tag, has_partial } => {
                let sub = if *has_partial {
                    "已保留下载进度".to_owned()
                } else {
                    tag.clone().unwrap_or_else(|| "可重新检查可用版本".into())
                };
                body.child(heading("下载已取消", sub))
                    .child(self.sources(t, cx))
                    .child(row().child(primary(if *has_partial {
                        "继续下载"
                    } else {
                        "重试"
                    })))
            }
            Event::Failed {
                title,
                detail,
                failed_source,
                has_partial,
                ..
            } => {
                let sub = failed_source
                    .map(ReleaseSource::label)
                    .unwrap_or("请重试或切换下载来源");
                body.child(heading(title, sub.into()))
                    .child(text(detail.clone(), BODY, t.danger))
                    .child(self.sources(t, cx))
                    .child(
                        row()
                            .gap(px(space::MD))
                            .child(self.frame.action(
                                cx,
                                t,
                                "在浏览器中下载",
                                Plain,
                                Command::Browser,
                                true,
                            ))
                            .child(primary(if *has_partial {
                                "继续下载"
                            } else {
                                "重试"
                            })),
                    )
            }
        };
        if self.low_integrity {
            body = body.child(text(
                "当前目录权限较低，建议移至“下载”文件夹后运行。",
                DETAIL,
                t.danger,
            ));
        }
        body
    }
}

impl Screen for Download {
    type Action = Command;
    fn frame(&self) -> &Frame {
        &self.frame
    }
    fn can_close(&self) -> bool {
        !matches!(self.phase, Event::Launching { .. })
    }
    fn act(&mut self, cmd: Command, _: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            Command::Source(mode) if mode != self.config.route_mode && can_switch(&self.phase) => {
                self.prepare(mode, cx)
            }
            Command::Cancel if interruptible(&self.phase) => {
                self.cancel.store(true, Ordering::Relaxed)
            }
            Command::Proceed => self.proceed(cx),
            Command::Browser => {
                if let Event::Failed { tag, .. } = &self.phase {
                    cx.open_url(&downloader::browser_release_url(
                        self.config.route_mode,
                        tag.as_deref(),
                    ));
                }
            }
            Command::Reveal => {
                if let Event::Prepared(p) = &self.phase
                    && p.cached
                {
                    cx.reveal_path(&p.final_path);
                }
            }
            _ => return,
        }
        cx.notify();
    }
}

impl Render for Download {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stage = match self.phase {
            Event::Checking { .. } => Stage::Checking,
            Event::Prepared(_) => Stage::Ready,
            Event::Downloading { .. } => Stage::Progress,
            Event::Verifying { .. } | Event::Downloaded { .. } => Stage::Verifying,
            Event::Launching { .. } | Event::Launched => Stage::Complete,
            Event::Failed { .. } | Event::Cancelled { .. } => Stage::Blocked,
        };
        let t = self.frame.begin(w, stage);
        let view = self
            .frame
            .shell(cx, t, self.can_close(), None, self.body(t, cx));
        self.frame.motion.finish(w);
        view
    }
}

#[cfg(test)]
mod tests {
    use super::{Event, ReleaseSource, Route, can_switch, failure, interruptible};

    #[test]
    fn mirror_switches_cannot_race_with_partial_file_writes_or_installation() {
        let checking = Event::Checking { mode: Route::Smart };
        assert!(can_switch(&checking) && interruptible(&checking));
        let downloading = Event::Downloading {
            tag: "v1.2.3".into(),
            source: ReleaseSource::Github,
            received: 8,
            total: 64,
            bytes_per_sec: 12,
            resumed: true,
        };
        assert!(!can_switch(&downloading) && interruptible(&downloading));
        for event in [
            Event::Verifying {
                tag: "v1.2.3".into(),
            },
            Event::Launching {
                tag: "v1.2.3".into(),
                cached: true,
            },
            Event::Launched,
        ] {
            assert!(!can_switch(&event) && !interruptible(&event));
        }
        assert!(can_switch(&failure("retry".into())));
        assert!(can_switch(&Event::Cancelled {
            tag: None,
            has_partial: true
        }));
    }

    /// Exercise the production GPUI widgets without network activity or process handoff.
    #[test]
    #[ignore = "requires a Windows desktop and D3D11"]
    fn hidden_download_window() {
        use super::{BootstrapConfig, Download, Frame, PreparedRelease, Screen, setup};
        use gpui::AppContext;
        let plan = |cached| {
            Event::Prepared(Box::new(PreparedRelease {
                candidates: vec![],
                tag: "v1.2.3".into(),
                primary_source: ReleaseSource::Github,
                installer_size: 1024,
                expected_sha256: String::new(),
                checksum_bytes: vec![],
                final_path: Default::default(),
                partial_path: Default::default(),
                checksum_path: Default::default(),
                cached,
                has_partial: false,
            }))
        };
        let phases = [
            plan(false),
            plan(true),
            Event::Downloading {
                tag: "v1.2.3".into(),
                source: ReleaseSource::Github,
                received: 128,
                total: 1024,
                bytes_per_sec: 80,
                resumed: true,
            },
            Event::Cancelled {
                tag: None,
                has_partial: true,
            },
            failure("网络连接失败".into()),
            Event::Verifying {
                tag: "v1.2.3".into(),
            },
            Event::Launching {
                tag: "v1.2.3".into(),
                cached: false,
            },
        ];
        dock_ui::application().unwrap().run(move |app| {
            let mut options = setup::options("Glide-Dock", 366., app);
            options.show = false;
            options.focus = false;
            let open = app.open_window(options, |w, app| {
                app.new(|cx| Download {
                    frame: Frame::new(w, cx),
                    config: BootstrapConfig::default(),
                    low_integrity: false,
                    phase: Event::Checking { mode: Route::Smart },
                    prepared: None,
                    cancel: Default::default(),
                })
            });
            app.spawn(async move |cx| {
                let handle = open.await.unwrap();
                for phase in phases {
                    handle
                        .update(cx, |s, _, cx| {
                            s.phase = phase;
                            assert_eq!(s.can_close(), !matches!(s.phase, Event::Launching { .. }));
                            cx.notify();
                        })
                        .unwrap();
                    cx.update_window(handle.into(), |_, w, app| w.draw(app).clear(app))
                        .unwrap();
                }
                handle.update(cx, |_, w, _| w.remove_window()).unwrap();
            })
            .detach()
        });
    }
}
