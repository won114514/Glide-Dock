//! Single-window shell and controls shared by the three setup executables.
use crate::motion::{Motion, Track};
use crate::{
    assets::{self, glyph},
    chrome::{Chrome, caption_button},
    theme::*,
};
use dock_core::theme::AccentColor;
use gpui::{prelude::*, *};
use std::cell::Cell;
use std::{cell::RefCell, rc::Rc, sync::Arc};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Scope,
    Ready,
    Document,
    Confirmation,
    Progress,
    Complete,
    Blocked,
    Checking,
    Verifying,
}

pub trait Screen: Render + Sized {
    type Action: Copy + 'static;
    fn act(&mut self, action: Self::Action, w: &mut Window, cx: &mut Context<Self>);
    fn can_close(&self) -> bool;
    fn frame(&self) -> &Frame;
    fn escape(&mut self, w: &mut Window, _: &mut Context<Self>) {
        if self.can_close() {
            w.remove_window()
        }
    }
}

pub fn options(title: &'static str, height: f32, cx: &App) -> WindowOptions {
    let mut width: f32 = 548.;
    let mut height = height;
    if let Some(screen) = cx.primary_display() {
        let bounds = screen.bounds().size;
        width = width.min((f32::from(bounds.width) - 32.).max(360.));
        height = height.min((f32::from(bounds.height) - 64.).max(280.));
    }
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        window_min_size: Some(size(px(360.), px(280.))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub fn run<V: Screen>(
    title: &'static str,
    height: f32,
    create: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
) -> Result<(), String> {
    // SAFETY: runs on the process UI thread before GPUI creates its first window.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _com = dock_platform_windows::ComGuard::sta();
    let result = Rc::new(RefCell::new(Ok(())));
    let out = result.clone();
    crate::application()
        .map_err(|e| e.to_string())?
        .run(move |cx| {
            let opening = cx.open_window(options(title, height, cx), move |w, cx| {
                cx.new(|cx| create(w, cx))
            });
            cx.spawn(async move |cx| {
                if let Err(e) = opening.await {
                    *out.borrow_mut() = Err(e.to_string());
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    result.replace(Ok(()))
}

pub fn row() -> Div {
    div().flex().items_center().gap(px(space::SM))
}

pub fn column() -> Div {
    div().flex().flex_col().w_full().flex_shrink_0()
}

pub fn text(label: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .text_size(px(size))
        .line_height(px(size + 7.))
        .text_color(color)
        .child(label.into())
}

impl Frame {
    pub fn button<V: Screen>(
        &self,
        cx: &Context<V>,
        t: Theme,
        label: &'static str,
        style: ButtonStyle,
        action: V::Action,
        enabled: bool,
    ) -> Stateful<Div> {
        let colors = t.button(style);
        let hot = self.motion.flag(
            Track::Button(label),
            enabled && self.hover.get() == Some(label),
            HOVER,
        );
        let el = row()
            .id(label)
            .role(Role::Button)
            .aria_label(label)
            .justify_center()
            .rounded(px(RADIUS))
            .border_1()
            .border_color(colors.border.unwrap_or_else(transparent_black))
            .bg(mix(colors.surface, colors.hover, hot))
            .text_color(colors.text)
            .when(style == ButtonStyle::Primary, |el| {
                el.font_weight(FontWeight::SEMIBOLD)
            })
            .flex_shrink_0();
        if !enabled {
            return el.opacity(0.46);
        }
        el.focusable()
            .tab_stop(true)
            .cursor_pointer()
            .on_hover(cx.listener(move |view, inside: &bool, _, cx| {
                let current = &view.frame().hover;
                if *inside || current.get() == Some(label) {
                    current.set(inside.then_some(label));
                    cx.notify();
                }
            }))
            .active(move |s| s.bg(colors.pressed))
            .focus_visible(move |s| {
                s.border_color(if style == ButtonStyle::Primary {
                    t.fg
                } else {
                    t.accent
                })
            })
            .on_key_down(cx.listener(move |v, e: &KeyDownEvent, w, cx| {
                if !e.is_held && matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    v.act(action, w, cx)
                }
            }))
            .on_click(cx.listener(move |v, event: &ClickEvent, w, cx| {
                cx.stop_propagation();
                if event.click_count() == 1 {
                    v.act(action, w, cx)
                }
            }))
    }

    pub fn action<V: Screen>(
        &self,
        cx: &Context<V>,
        t: Theme,
        label: &'static str,
        style: ButtonStyle,
        a: V::Action,
        enabled: bool,
    ) -> Stateful<Div> {
        self.button(cx, t, label, style, a, enabled)
            .h(px(SETUP_ACTION))
            .rounded(px(ROW_RADIUS))
            .px(px(space::LG))
            .child(label)
    }

    pub fn progress(&self, t: Theme, percent: u8, message: impl Into<SharedString>) -> Div {
        let percent = percent.min(100);
        let fraction = self
            .motion
            .value(Track::Progress, percent as f32 / 100., SELECT);
        column()
            .gap(px(space::MD))
            .child(
                row()
                    .justify_between()
                    .child(text(message, BODY, t.fg).flex_1().min_w_0())
                    .child(
                        text(format!("{percent}%"), BODY, t.accent)
                            .font_weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(
                div()
                    .id("progress")
                    .role(Role::ProgressIndicator)
                    .aria_label("进度")
                    .aria_numeric_value(percent as f64)
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(100.)
                    .bg(t.line)
                    .rounded_full()
                    .h(px(space::SM))
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(t.accent)
                            .w(relative(fraction)),
                    ),
            )
    }
}

pub struct Frame {
    pub motion: Motion,
    enabled: Cell<bool>,
    hover: Cell<Option<&'static str>>,
    stage: Option<Stage>,
    focus: FocusHandle,
    chrome: Chrome,
    mark: Option<Arc<RenderImage>>,
    pub compact: bool,
    pub short: bool,
    inset: f32,
    vertical_inset: f32,
}
impl Frame {
    pub fn new<V: Screen>(w: &mut Window, cx: &mut Context<V>) -> Self {
        cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
        let focus = cx.focus_handle();
        cx.observe_window_activation(w, |v, w, cx| {
            if w.is_window_active() {
                v.frame()
                    .enabled
                    .set(dock_platform_windows::animations_enabled());
                cx.notify();
            }
        })
        .detach();
        w.focus(&focus, cx);
        let weak = cx.weak_entity();
        w.on_window_should_close(cx, move |_, cx| {
            weak.upgrade().is_none_or(|v| v.read(cx).can_close())
        });
        Self {
            focus,
            chrome: Chrome::default(),
            motion: Motion::default(),
            enabled: Cell::new(dock_platform_windows::animations_enabled()),
            hover: Cell::new(None),
            stage: None,
            mark: assets::png(assets::MARK),
            compact: false,
            short: false,
            inset: space::PAGE,
            vertical_inset: 1.,
        }
    }

    pub fn begin(&mut self, w: &Window, stage: Stage) -> Theme {
        self.motion.begin(self.enabled.get());
        if self.stage != Some(stage) {
            self.stage = Some(stage);
            self.hover.set(None);
            self.motion.restart(Track::Page);
        }
        let width = f32::from(w.viewport_size().width);
        let height = f32::from(w.viewport_size().height);
        self.compact = width < 485.;
        self.short = height < 420.;
        // Blend padding while the native window is moving through a breakpoint.
        self.inset =
            space::INSET + (space::PAGE - space::INSET) * ((width - 400.) / 88.).clamp(0., 1.);
        self.vertical_inset = ((height - 382.) / 62.).clamp(0., 1.);
        let dark = matches!(
            w.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        self.chrome.sync(w, dark);
        Theme::new(dark, AccentColor::Blue)
    }

    pub fn check(&self, t: Theme, label: &'static str, checked: bool, edge: f32) -> Div {
        let pos = self.motion.flag(Track::Selection(label), checked, SELECT);
        div()
            .size(px(edge))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .items_center()
            .rounded(px(space::XS))
            .border_1()
            .border_color(mix(t.track, t.accent, pos))
            .bg(mix(t.surface, t.accent, pos))
            .child(glyph("tick", CONTROL_TEXT, t.on_accent.opacity(pos)))
    }

    pub fn brand_tile(&self, t: Theme, edge: f32) -> Div {
        div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(edge))
            .rounded(px(edge * 0.225))
            .bg(t.surface)
            .border_1()
            .border_color(t.fg.opacity(0.10))
            .when_some(self.mark.clone(), |d, im| {
                d.child(img(im).size(px(edge * 0.90)))
            })
    }

    pub fn reset_focus(&self, w: &mut Window, cx: &mut App) {
        w.focus(&self.focus, cx);
    }

    pub fn heading(
        &self,
        t: Theme,
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
    ) -> Div {
        row()
            .w_full()
            .gap(px(space::LG))
            .flex_shrink_0()
            .when_some(self.mark.clone(), |el, im| {
                el.child(
                    img(im)
                        .size(px(if self.compact { 44. } else { 54. }))
                        .flex_shrink_0(),
                )
            })
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .gap(px(space::XS))
                    .child(
                        text(
                            title,
                            if self.compact { COMPACT_TITLE } else { TITLE },
                            t.fg,
                        )
                        .id("heading")
                        .role(Role::Heading)
                        .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(text(detail, DETAIL, t.muted)),
            )
    }

    pub fn shell<V: Screen>(
        &self,
        cx: &Context<V>,
        t: Theme,
        closable: bool,
        back: Option<V::Action>,
        body: Div,
    ) -> Div {
        let mut bar = row()
            .w_full()
            .h(px(CAPTION_BUTTON_HEIGHT))
            .flex_shrink_0()
            .gap_0()
            .when_some(back, |bar, action| {
                bar.child(
                    self.button(cx, t, "返回选择安装方式", ButtonStyle::Quiet, action, true)
                        .ml(px(space::TIGHT))
                        .h(px(30.))
                        .w(px(36.))
                        .child(glyph("arrow-left", 18., t.muted)),
                )
            })
            .child(
                div()
                    .h_full()
                    .flex_1()
                    .window_control_area(WindowControlArea::Drag),
            );
        for (name, icon, control) in [
            ("最小化", "min", WindowControlArea::Min),
            ("关闭", "close", WindowControlArea::Close),
        ] {
            let close = control == WindowControlArea::Close;
            let enabled = !close || closable;
            let button = caption_button(t, name, icon, control, enabled);
            bar = bar.child(button.when(enabled, |el| {
                el.on_click(cx.listener(move |v, _, w, _| {
                    if !close {
                        w.minimize_window()
                    } else if v.can_close() {
                        w.remove_window()
                    }
                }))
            }));
        }
        column()
            .size_full()
            .bg(t.canvas)
            .text_color(t.fg)
            .text_size(px(BODY))
            .line_height(px(BODY_LINE))
            .font(Font {
                fallbacks: Some(FontFallbacks(Arc::new(vec![
                    "Microsoft YaHei UI".into(),
                    "Microsoft YaHei".into(),
                ]))),
                ..font("Segoe UI")
            })
            .track_focus(&self.focus)
            .on_key_down(cx.listener(
                |v, e: &KeyDownEvent, w, cx| match e.keystroke.key.as_str() {
                    "tab" if e.keystroke.modifiers.shift => w.focus_prev(cx),
                    "tab" => w.focus_next(cx),
                    "escape" if !e.is_held => v.escape(w, cx),
                    _ => {}
                },
            ))
            .child(bar)
            .child(
                div()
                    .id("body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        column()
                            .min_h_full()
                            .items_center()
                            .justify_center()
                            .px(px(self.inset))
                            .pt(px(space::SM * self.vertical_inset))
                            .pb(px(space::MD + space::XL * self.vertical_inset))
                            .child(body.max_w(px(524.)).opacity(self.motion.page_opacity())),
                    ),
            )
    }
}
