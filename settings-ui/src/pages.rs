//! Settings pages use the same rows for ordinary navigation and search destinations.
use crate::{
    assets::glyph,
    components::{Style, Ui, actions, col, label, row},
    native::Picker,
    panel::{Action, Kind},
    settings::{Edit, Page, Slider, preset, show_yield},
    theme::{ACCENTS, CONTROL_TEXT, DETAIL, ROW, ROW_RADIUS, Theme, space},
};
use dock_core::{
    ConfigExportKind,
    fonts::{FOLLOW_ZH_FONT_ID, SYSTEM_FONT_ID},
    models::{AutoHideMode, BackgroundStyle, DockLayer, HoverPreset, LaunchPreset, RenderMode},
    settings_ipc::{ReleaseRouteMode, SettingsCommand as Cmd, StartupChoice},
    theme::ThemeMode,
};
use gpui::{prelude::*, *};

const INDEX: &[(Page, &[&str])] = &[
    (
        Page::General,
        &[
            "颜色主题",
            "中文字体",
            "英文字体",
            "字体资源管理器",
            "开机自启动",
            "启动方式",
            "配置目录",
            "重新加载",
            "导入配置",
            "导出完整配置",
            "导出设置",
            "恢复默认",
        ],
    ),
    (
        Page::Appearance,
        &[
            "强调色",
            "背景材质",
            "实时折射",
            "精确折射",
            "背景透明度",
            "渲染模式",
            "当前图标包",
            "图标与图标包管理器",
            "图标大小",
            "图标间距",
            "背景内边距",
            "背景圆角",
            "屏幕边缘距离",
            "水平位置微调",
        ],
    ),
    (
        Page::Behavior,
        &[
            "Dock 层级",
            "自动隐藏 Dock",
            "隐藏时机",
            "收起延迟",
            "底边悬停唤出",
            "全屏应用让步",
            "呼出 / 隐藏 Dock",
            "快捷键",
            "悬停放大",
            "点击已运行应用切换或最小化",
            "应用启动动画",
            "悬停显示名称",
            "运行状态指示点",
            "锁定图标位置",
        ],
    ),
    (
        Page::Motion,
        &[
            "启用动效",
            "跟随系统减少动态效果",
            "悬停动效",
            "启动动效",
            "最大放大倍率",
            "动画响应时间",
            "高级选项",
            "弹性强度",
            "悬停影响范围",
            "复制动画配置",
        ],
    ),
    (
        Page::Diagnostics,
        &[
            "复制诊断报告",
            "日志目录",
            "设备型号",
            "操作系统",
            "处理器与内存",
            "图形适配器",
            "显示器配置",
            "当前渲染引擎",
            "运行状态",
            "运行权限",
            "主进程 PID",
            "内存",
            "Explorer PID",
            "守护进程",
            "路径与快捷方式",
            "程序路径",
            "配置文件",
            "开始菜单快捷方式",
        ],
    ),
    (
        Page::About,
        &[
            "检查更新",
            "下载线路",
            "启动时自动检查",
            "定时检查频率",
            "更新就绪弹窗通知",
            "问题反馈",
            "当前版本",
        ],
    ),
    (
        Page::Announcements,
        &["自动接收官方公告", "重要公告弹窗提醒"],
    ),
    (Page::Support, &["Microsoft Store", "赞助"]),
    (Page::Licenses, &["开源许可", "字体授权"]),
];
pub fn results(query: &str) -> Vec<(Page, &'static str)> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return vec![];
    }
    let mut results = vec![];
    for &(page, fields) in INDEX {
        if page.title().to_lowercase().contains(&query) {
            results.push((page, page.title()))
        }
        for &title in fields {
            let aliases = match title {
                "背景材质" => "背景效果",
                "实时折射" => "实时背景 系统合成器 背景柔化 动态壁纸 壁纸折射",
                "精确折射" => "液态玻璃 系统合成器 曲面折射 分区折射 边缘折射 边缘增强",
                "颜色主题" => "深色 浅色 跟随系统 暗黑",
                "强调色" => "蓝色 青绿 紫罗兰 暖橙 玫瑰",
                "启动方式" => "计划任务 注册表",
                "悬停动效" => "glide zoom bounce wave fluid press glow perspective",
                "启动动效" => "glide launch triple bounce ripple pulse",
                "下载线路" => "github cnb 智能优选",
                "定时检查频率" => "更新",
                "赞助" => "赞赏 支持 微信 支付宝",
                "字体授权" => "字体许可 ofl",
                "隐藏时机" => "智能隐藏",
                "渲染模式" => "显卡 gpu 加速 智能模式 自动 auto",
                "恢复默认" => "重置",
                _ => "",
            };
            let option_matches = match title {
                "背景材质" => BackgroundStyle::ALL
                    .iter()
                    .any(|style| style.label().contains(&query) || style.id().contains(&query)),
                "渲染模式" => RenderMode::ALL
                    .iter()
                    .any(|mode| mode.label().to_lowercase().contains(&query)),
                _ => false,
            };
            if title.to_lowercase().contains(&query) || aliases.contains(&query) || option_matches {
                results.push((page, title))
            }
        }
    }
    results.sort_by_key(|(_, title)| !title.eq_ignore_ascii_case(&query));
    results
}

impl Ui<'_, '_> {
    pub fn settings(&self) -> Div {
        let p = self.p;
        if !self.query.trim().is_empty() {
            let entries = results(self.query);
            let heading = self.section().child(self.title("搜索结果")).child(
                self.note(format!("找到 {} 个相关设置", entries.len()))
                    .mb(px(space::SM)),
            );
            // Include the per-result margin in the inset. Keyboard travel stays 52 DIP.
            let result_pad = if self.slim { space::MD } else { space::SM };
            let mut list = self
                .glass_surface()
                .px(px(result_pad))
                .py(px(result_pad - space::XXS));
            if entries.is_empty() {
                list = list.child(
                    self.note("试试输入功能名称，例如「图标大小」或「快捷键」。")
                        .p(px(space::MD)),
                );
            }
            // Panel::keys scrolls by one 52 DIP result at a time. Use both
            // lines inside that height when the page name won't fit beside it.
            for (index, (page, title)) in entries.into_iter().enumerate() {
                let selected = index == p.search_index;
                list = list.child(
                    self.interactive(
                        title,
                        Action::Locate(page, title),
                        transparent_black(),
                        transparent_black(),
                        true,
                    )
                    .map(|el| self.glass_row(el, selected))
                    .aria_selected(selected)
                    .h(px(48.))
                    .my(px(space::XXS))
                    .rounded(px(ROW_RADIUS))
                    .px(px(space::MD))
                    .flex()
                    .items_center()
                    .gap(px(space::SM))
                    .child(self.nav_icon(page, if selected { 1. } else { 0. }))
                    .when(!self.slim, |r| {
                        r.child(self.text(title))
                            .child(self.spacer())
                            .child(self.note(page.title()))
                    })
                    .when(self.slim, |r| {
                        r.child(
                            col()
                                .flex_1()
                                .child(self.text(title))
                                .child(self.note(page.title())),
                        )
                    })
                    .child(glyph("right", 14., self.t.muted)),
                );
            }
            return heading.child(list);
        }
        let content = self.section();
        let body = match p.page {
            Page::General => self.general(),
            Page::Appearance => self.appearance(),
            Page::Behavior => self.behavior(),
            Page::Motion => self.motion(),
            Page::Diagnostics => self.diagnostics(),
            Page::About => return self.about(),
            Page::Support => self.support(),
            Page::Licenses => self.licenses(),
            Page::Announcements => self.announcements(),
        };
        // Child page titles share the fixed header above the viewport.
        content
            .when(p.page == p.page.parent(), |el| {
                el.child(self.page_title(p.page.title()))
            })
            .child(body.mt(px(if p.page == Page::Licenses {
                space::XS
            } else {
                space::AFTER_TITLE
            })))
    }
    fn general(&self) -> Div {
        let d = self.d;
        let a = &d.values.appearance;
        let theme = self.glass_group().child(self.choice(
            "颜色主题",
            "同时应用到 Dock 和设置窗口",
            &[
                (ThemeMode::System, "跟随系统"),
                (ThemeMode::Light, "浅色"),
                (ThemeMode::Dark, "深色"),
            ],
            a.theme,
            Edit::Theme,
            true,
        ));
        let mut fonts = self.glass_group();
        for en in [false, true] {
            let id = if en {
                a.dock_font_en.as_id()
            } else {
                a.dock_font.as_id()
            };
            let mut list = vec![];
            if en {
                list.push((FOLLOW_ZH_FONT_ID, "跟随中文字体".to_string()))
            }
            list.push((
                SYSTEM_FONT_ID,
                if en {
                    "系统默认 · Segoe UI"
                } else {
                    "系统默认 · 微软雅黑"
                }
                .to_string(),
            ));
            for f in &d.available_fonts {
                if f.installed
                    && (if en {
                        f.language.supports_english()
                    } else {
                        f.language.supports_chinese()
                    })
                {
                    list.push((&f.id, f.picker_label()))
                }
            }
            let selected = list
                .iter()
                .position(|x| x.0 == id)
                .unwrap_or(usize::from(en));
            let options = list
                .into_iter()
                .map(|(id, name)| {
                    (
                        name,
                        Action::Edit(if en {
                            Edit::English(id.into())
                        } else {
                            Edit::Chinese(id.into())
                        }),
                    )
                })
                .collect();
            let title = if en { "英文字体" } else { "中文字体" };
            fonts = fonts.child(self.field(title, "", self.select(title, options, selected, true)))
        }
        let installed = d.available_fonts.iter().filter(|f| f.installed).count();
        let fonts = fonts.child(self.field(
            "字体资源管理器",
            format!("已安装 {installed} 套字体，可导入本地字体或从云端下载"),
            self.button("管理字体", Action::Show(Kind::Fonts)),
        ));
        let mut startup = self.glass_group().child(self.switch(
            "开机自启动",
            "登录 Windows 时自动运行 Glide-Dock",
            d.startup_enabled,
            Edit::Startup(!d.startup_enabled),
        ));
        if d.startup_enabled && !d.store {
            startup = startup.child(self.choice(
                "启动方式",
                "",
                &[
                    (StartupChoice::Task, "计划任务（推荐）"),
                    (StartupChoice::Run, "注册表兼容"),
                ],
                d.startup_mode,
                Edit::Method,
                true,
            ))
        }
        let config = self
            .glass_group()
            .child(
                self.field(
                    "配置目录",
                    "",
                    actions()
                        .child(self.button("打开目录", Cmd::OpenConfigDirectory))
                        .child(self.button("重新加载", Cmd::Reload)),
                ),
            )
            .child(self.field(
                "导入配置",
                "导入前自动备份当前配置",
                self.button("导入配置", Picker::Import),
            ))
            .child(
                self.field(
                    "导出完整配置",
                    "完整配置包含 Dock 应用，可用于换机迁移",
                    actions()
                        .child(self.button("导出设置", Picker::Export(ConfigExportKind::Settings)))
                        .child(self.button("导出完整配置", Picker::Export(ConfigExportKind::Full))),
                ),
            )
            .child(self.field(
                "恢复默认",
                "",
                self.btn(
                    "恢复默认",
                    Style::Danger,
                    Action::Confirm("恢复默认设置？", "当前的自定义设置将被重置。", Cmd::Reset),
                    true,
                ),
            ));
        self.section()
            .child(self.heading("主题"))
            .child(theme)
            .child(self.group("字体"))
            .child(fonts)
            .child(self.group("启动"))
            .child(startup)
            .child(self.group("配置"))
            .child(config)
    }
    fn appearance(&self) -> Div {
        let a = &self.d.values.appearance;
        let t = self.t;
        let mut chips = row().gap(px(space::ROW_PAD));
        for (idx, &(accent, title)) in ACCENTS.iter().enumerate() {
            let color = Theme::swatch(t.dark, idx);
            let active = accent == a.accent;
            let selected = self.selection(title, active);
            chips = chips.child(
                self.interactive(
                    title,
                    Edit::Accent(accent),
                    transparent_black(),
                    color.opacity(0.09),
                    true,
                )
                .map(|el| {
                    // Only the clear outer ring is magnified. Preserve the
                    // actual swatch hue and its keyboard hit target.
                    let hover = self.last_hover();
                    el.relative().active(|s| s.bg(transparent_black())).child(
                        crate::material::Lens {
                            hover,
                            press: 0.,
                            selected,
                        }
                        .layer(t, 15., selected.max(hover)),
                    )
                })
                .size(px(29.))
                .flex()
                .justify_center()
                .items_center()
                .aria_selected(active)
                .rounded_full()
                .border_color(color.opacity(selected))
                .child(
                    row()
                        .justify_center()
                        .size(px(21.))
                        .rounded_full()
                        .bg(color)
                        .when(selected > 0., |r| {
                            r.child(glyph("tick", 14., t.on_accent.opacity(selected)))
                        }),
                ),
            )
        }
        let materials = BackgroundStyle::ALL.map(|style| (style, style.label()));
        let mut materials_group = self
            .glass_group()
            .child(self.field("强调色", "", chips))
            .child(self.choice(
                "背景材质",
                "",
                &materials,
                a.background_style,
                Edit::Material,
                true,
            ))
            .child(self.slider(
                "背景透明度",
                Slider::Opacity,
                a.background_style != BackgroundStyle::Transparent,
            ));
        if a.background_style == BackgroundStyle::LiquidGlass {
            materials_group = materials_group
                .child(self.switch(
                    "实时折射",
                    "让边缘随窗口和动态壁纸实时折射。关闭后，背景仍实时柔化。",
                    a.liquid_window_refraction,
                    Edit::Refraction(!a.liquid_window_refraction),
                ))
                .child(self.field(
                    "精确折射",
                    "加强底板边缘和圆角的折射。背景仍随窗口和动态壁纸实时变化，效果取决于系统支持。",
                    self.toggle(
                        "精确折射",
                        a.precise_liquid_refraction,
                        Edit::PreciseRefraction(!a.precise_liquid_refraction),
                        a.liquid_window_refraction,
                    ),
                ));
        }
        let materials_group = materials_group.child(self.choice(
            "渲染模式",
            "智能选择会自动决定使用 CPU 还是 GPU 绘制 Dock",
            &RenderMode::ALL.map(|mode| (mode, mode.label())),
            a.render_mode,
            Edit::RenderMode,
            true,
        ));
        let mut sizes = self.glass_group();
        for (title, id) in [
            ("图标大小", Slider::Size),
            ("图标间距", Slider::Spacing),
            ("背景内边距", Slider::Padding),
            ("背景圆角", Slider::Radius),
            ("屏幕边缘距离", Slider::Edge),
            ("水平位置微调", Slider::Offset),
        ] {
            sizes = sizes.child(self.slider(title, id, true))
        }
        let mut options = vec![(
            "程序默认图标".into(),
            Cmd::ApplyIconPack(String::new()).into(),
        )];
        let mut selected = 0;
        for pack in &self.d.icon_packs {
            if pack.id == self.d.icon_manage.active_pack_id {
                selected = options.len()
            }
            options.push((
                pack.name.clone(),
                Cmd::ApplyIconPack(pack.id.clone()).into(),
            ))
        }
        let unmatched = self
            .d
            .dock_item_icons
            .iter()
            .filter(|i| i.unmatched)
            .count();
        let icons = self
            .glass_group()
            .child(self.field(
                "当前图标包",
                "未匹配的应用继续使用原图标",
                self.select("当前图标包", options, selected, !self.d.icon_manage.busy),
            ))
            .child(self.field(
                "图标与图标包管理器",
                format!(
                    "{} 个图标包，{unmatched} 个未匹配项",
                    self.d.icon_packs.len()
                ),
                self.button("管理图标", Action::Show(Kind::Icons)),
            ));
        self.section()
            .child(self.heading("颜色与材质"))
            .child(materials_group)
            .child(self.group("尺寸与间距"))
            .child(sizes)
            .child(self.group("图标与图标包"))
            .child(icons)
    }
    fn behavior(&self) -> Div {
        let d = self.d;
        let v = &d.values;
        let b = &v.behavior;
        let mut display = self
            .glass_group()
            .child(self.choice(
                "Dock 层级",
                "",
                &[
                    (DockLayer::Desktop, "桌面同级"),
                    (DockLayer::Dynamic, "动态层级"),
                    (DockLayer::Topmost, "始终置顶"),
                ],
                v.appearance.layer,
                Edit::Layer,
                true,
            ))
            .child(self.switch("自动隐藏 Dock", "", b.auto_hide, Edit::Hide(!b.auto_hide)));
        if b.auto_hide {
            display = display
                .child(self.choice(
                    "隐藏时机",
                    "",
                    &[
                        (AutoHideMode::Always, "始终"),
                        (AutoHideMode::Smart, "窗口遮挡时"),
                    ],
                    b.auto_hide_mode,
                    Edit::Timing,
                    true,
                ))
                .child(self.slider("收起延迟", Slider::Delay, true))
        }
        display = display.child(self.switch(
            "底边悬停唤出",
            "",
            b.edge_reveal,
            Edit::Reveal(!b.edge_reveal),
        ));
        if show_yield(v) {
            display = display.child(self.switch(
                "全屏应用让步",
                "",
                b.yield_to_fullscreen,
                Edit::Yield(!b.yield_to_fullscreen),
            ))
        }
        let key = b.toggle_hotkey.clone();
        let mut shortcuts = self.glass_group().child(self.switch(
            "呼出 / 隐藏 Dock",
            "",
            key.enabled,
            Edit::Shortcut(!key.enabled),
        ));
        if key.enabled {
            let recording = self.p.recording.as_deref();
            let button = if recording.is_some() {
                "取消录制"
            } else {
                "录制快捷键"
            };
            let hint = match recording {
                Some("") => "请按下组合键，Esc 取消",
                Some(hint) => hint,
                None => &d.toggle_hotkey_status.status,
            };
            let mut presets = vec![];
            for vk in [0, 0x20, 0xc0] {
                let k = preset(vk);
                presets.push((k.format_label(), Edit::Key(k).into()))
            }
            let text = key.format_label();
            let current = presets.iter().position(|v| v.0 == text).unwrap_or_else(|| {
                presets.push((text.clone(), Edit::Key(key).into()));
                3
            });
            shortcuts = shortcuts
                .child(
                    self.field(
                        "快捷键",
                        hint.to_string(),
                        actions()
                            .child(self.select("快捷键", presets, current, recording.is_none()))
                            .child(self.btn(
                                button,
                                if recording.is_some() {
                                    Style::Selected
                                } else {
                                    Style::Plain
                                },
                                Action::Record,
                                true,
                            )),
                    ),
                )
                .when(
                    !d.toggle_hotkey_status.active && !d.toggle_hotkey_status.status.is_empty(),
                    |r| {
                        r.child(
                            self.status("当前快捷键未注册，请检查冲突。", true)
                                .mb(px(space::SM)),
                        )
                    },
                )
        }
        let interaction = self
            .glass_group()
            .child(self.switch(
                "悬停放大",
                "",
                b.magnification,
                Edit::Magnify(!b.magnification),
            ))
            .child(self.switch(
                "点击已运行应用切换或最小化",
                "",
                b.focus_running_window,
                Edit::Focus(!b.focus_running_window),
            ))
            .child(self.switch(
                "应用启动动画",
                "",
                b.launch_animation,
                Edit::Launch(!b.launch_animation),
            ))
            .child(self.switch(
                "悬停显示名称",
                "",
                b.show_tooltips,
                Edit::Tooltip(!b.show_tooltips),
            ))
            .child(self.switch(
                "运行状态指示点",
                "",
                b.show_running_indicator,
                Edit::Indicator(!b.show_running_indicator),
            ))
            .child(self.switch(
                "锁定图标位置",
                "防止意外移动或移除应用",
                b.locked,
                Edit::Lock(!b.locked),
            ));
        self.section()
            .child(self.heading("显示模式"))
            .child(display)
            .child(self.group("全局快捷键"))
            .child(shortcuts)
            .child(self.group("交互"))
            .child(interaction)
    }
    fn motion(&self) -> Div {
        let m = &self.d.values.motion;
        let b = &self.d.values.behavior;
        let preferences = self
            .glass_group()
            .child(self.switch("启用动效", "", m.enabled, Edit::Motion(!m.enabled)))
            .child(self.switch(
                "跟随系统减少动态效果",
                "尊重 Windows 辅助功能中的动画设置",
                m.respect_reduced_motion,
                Edit::Reduced(!m.respect_reduced_motion),
            ));
        let mut c = self
            .section()
            .child(self.heading("动画偏好"))
            .child(preferences);
        if m.enabled {
            let h = HoverPreset::ALL
                .into_iter()
                .zip([
                    "Glide Zoom · 平滑放大",
                    "Bounce · 轻柔弹起",
                    "Wave · 依次传递",
                    "Fluid Press · 按压反馈",
                    "Glow · 柔和光晕",
                    "Perspective · 轻微倾斜",
                ])
                .collect::<Vec<_>>();
            let launch = LaunchPreset::ALL
                .into_iter()
                .zip([
                    "Glide Launch · 快速上浮",
                    "Triple Bounce · 三次弹跳",
                    "Ripple Launch · 光环扩散",
                    "Pulse Launch · 脉冲光晕",
                ])
                .collect::<Vec<_>>();
            let presets = self
                .glass_group()
                .child(self.choice(
                    "悬停动效",
                    if b.magnification {
                        ""
                    } else {
                        "请先在行为页开启悬停放大"
                    },
                    &h,
                    m.hover_preset,
                    Edit::Hover,
                    b.magnification,
                ))
                .child(self.choice(
                    "启动动效",
                    if b.launch_animation {
                        ""
                    } else {
                        "请先在行为页开启应用启动动画"
                    },
                    &launch,
                    m.launch_preset,
                    Edit::Animation,
                    b.launch_animation,
                ));
            let mut parameters = self
                .glass_group()
                .child(self.slider("最大放大倍率", Slider::Scale, b.magnification))
                .child(self.slider("动画响应时间", Slider::Hover, true))
                .child(
                    self.field(
                        "高级选项",
                        "",
                        self.btn(
                            if self.p.advanced { "收起" } else { "展开" },
                            if self.p.advanced {
                                Style::Selected
                            } else {
                                Style::Plain
                            },
                            Action::Advanced,
                            true,
                        )
                        .gap(px(space::XS))
                        .child(glyph(
                            if self.p.advanced { "up" } else { "down" },
                            14.,
                            self.t.muted,
                        ))
                        .aria_expanded(self.p.advanced),
                    ),
                );
            let open = self.p.motion.flag(
                dock_ui::motion::Track::Fold,
                self.p.advanced,
                crate::theme::EXPAND,
            );
            if self.p.advanced || open > 0. {
                let sliders = self
                    .section()
                    .child(self.slider("弹性强度", Slider::Elasticity, self.p.advanced))
                    .child(self.slider(
                        "悬停影响范围",
                        Slider::Range,
                        self.p.advanced && b.magnification,
                    ));
                parameters = parameters.child(self.p.motion.fold(sliders, open));
            }
            c = c
                .child(self.group("动画预设"))
                .child(presets)
                .child(self.group("效果参数"))
                .child(parameters);
        }
        c.child(
            self.destination(
                "复制动画配置",
                actions()
                    .mt(px(space::LG))
                    .child(self.button("复制动画配置", Cmd::CopyMotionConfig)),
            ),
        )
    }
    fn diagnostics(&self) -> Div {
        let d = &self.d.diagnostics_view;
        let mut c = self.section().child(
            self.destination(
                "复制诊断报告",
                actions()
                    .mb(px(space::SM))
                    .child(self.primary("复制诊断报告", Cmd::CopyDiagnostics))
                    .child(self.button("打开日志目录", Cmd::OpenLogDirectory))
                    .child(self.button("打开配置目录", Cmd::OpenConfigDirectory))
                    .child(self.button("问题反馈", Cmd::OpenGithubIssues)),
            ),
        );
        for (group, pairs) in [
            (
                "硬件与设备信息",
                vec![
                    ("设备型号", &d.device_model),
                    ("操作系统", &d.os_version),
                    ("处理器与内存", &d.cpu_memory),
                    ("图形适配器", &d.gpu_name),
                    ("显示器配置", &d.displays),
                    ("当前渲染引擎", &d.renderer_mode),
                ],
            ),
            (
                "运行状态",
                vec![
                    ("当前版本", &d.version),
                    ("主进程 PID", &d.pid),
                    ("内存", &d.memory),
                    ("守护进程", &d.guard),
                    ("Explorer PID", &d.explorer_pid),
                    ("运行权限", &d.privilege),
                ],
            ),
            (
                "环境与字体",
                vec![
                    ("UAC 状态", &d.uac),
                    ("开机自启", &d.startup),
                    ("兼容性标记", &d.compatibility),
                    ("中文字体", &d.dock_zh_font),
                    ("英文字体", &d.dock_en_font),
                ],
            ),
            (
                "路径与快捷方式",
                vec![
                    ("程序路径", &d.exe_path),
                    ("配置文件", &d.config_path),
                    ("日志目录", &d.log_dir),
                    ("开始菜单快捷方式", &d.shortcut),
                ],
            ),
        ] {
            let mut rows = self.glass_group();
            for (key, value) in pairs {
                let line = self.line(
                    key,
                    if value.is_empty() {
                        "—"
                    } else {
                        value.as_str()
                    }
                    .to_owned(),
                );
                rows = rows.child(line.when(group == "路径与快捷方式", |r| {
                    r.child(self.button("复制", Action::Copy(value.clone())))
                }));
            }
            c = c.child(self.group(group)).child(rows);
        }
        c
    }
    fn about_link(&self, name: &'static str, cmd: Cmd) -> Stateful<Div> {
        let t = self.t;
        let feedback = matches!(cmd, Cmd::OpenGithubIssues);
        let caption = match cmd {
            Cmd::OpenGithubReleases if self.slim => "GitHub",
            Cmd::OpenCnbReleases if self.slim => "CNB",
            _ => name,
        };
        self.glass_link(self.interactive(
            name,
            cmd,
            transparent_black(),
            t.accent.opacity(0.09),
            true,
        ))
        .debug_selector(|| name.to_owned())
        .role(Role::Link)
        .flex()
        .items_center()
        .gap(px(space::XS))
        .h(px(30.))
        .px(px(space::SM))
        .when(feedback, |link| {
            link.child(glyph("feedback", 15., t.accent))
        })
        .child(label(
            caption,
            CONTROL_TEXT,
            if feedback { t.accent } else { t.muted },
        ))
        .when(!feedback, |link| {
            link.child(glyph("external", 14., t.muted))
        })
    }
    fn about(&self) -> Div {
        let d = self.d;
        let u = &d.update_view;
        let store = d.store || u.store;
        let edition = if store {
            "Microsoft Store 版"
        } else if u.managed {
            "安装版"
        } else {
            "便携版"
        };
        let identity = actions()
            .gap_x(px(space::MD))
            .gap_y(px(space::XS))
            .child(self.page_title("Glide-Dock"))
            .child(label(
                format!("v{}  ·  {edition}", d.app_version),
                CONTROL_TEXT,
                self.t.muted,
            ));
        let links = actions()
            // Keep the link padding clickable while aligning its first glyph with the title.
            .ml(px(-space::SM - 1.))
            .gap(px(space::XS))
            .child(self.about_link("问题反馈", Cmd::OpenGithubIssues))
            .when(!store, |r| {
                r.child(self.about_link("GitHub 发布页", Cmd::OpenGithubReleases))
                    .child(self.about_link("CNB 发布页", Cmd::OpenCnbReleases))
            });
        let mut c = self.section().child(
            self.destination(
                "当前版本",
                self.section()
                    .gap(px(space::SM))
                    .child(identity)
                    .child(links),
            ),
        );
        let mut controls = actions();
        if u.managed || store {
            controls = controls.child(self.btn(
                if u.checking {
                    "正在检查…"
                } else {
                    "检查更新"
                },
                Style::Plain,
                Cmd::CheckForUpdates,
                !u.checking && !u.downloading && !u.launching,
            ));
            if !u.latest_version.is_empty() || u.downloading || u.ready {
                controls = if store {
                    controls.child(self.btn(
                        "下载并安装",
                        Style::Plain,
                        Cmd::InstallUpdate,
                        !u.launching && !u.checking,
                    ))
                } else {
                    controls.child(self.button(
                        if u.ready {
                            "查看并安装"
                        } else if u.downloading {
                            "查看下载进度"
                        } else {
                            "查看更新"
                        },
                        Action::Show(Kind::Update),
                    ))
                }
            }
        }
        let status = if u.error.is_empty() {
            self.note(u.status.clone())
        } else {
            self.status(&u.error, true)
        };
        let mut updates = self.glass_group().child(
            self.destination(
                "检查更新",
                row()
                    .justify_between()
                    .gap(px(space::MD))
                    .py(px(space::MD))
                    .when(self.slim, |r| r.flex_col().items_start())
                    .child(status)
                    .when(u.managed || store, |r| r.child(controls)),
            ),
        );
        if u.managed && !store {
            for (key, value) in [
                ("最新版本", &u.latest_version),
                ("CNB 国内源", &u.cnb_status),
                ("GitHub 国际源", &u.github_status),
                ("上次检查", &u.last_check_text),
            ] {
                if !value.is_empty() {
                    updates = updates.child(self.line(key, value.clone()))
                }
            }
            if u.downloading {
                updates = updates.child(self.meter(u.progress).py(px(space::SM)))
            }
        }
        c = c.child(self.group("软件更新")).child(updates);
        if !store {
            let preferences = self
                .glass_group()
                .child(self.switch(
                    "启动时自动检查",
                    "",
                    u.check_on_startup,
                    Edit::Check(!u.check_on_startup),
                ))
                .child(self.choice(
                    "定时检查频率",
                    "",
                    &[
                        (0, "关闭"),
                        (1, "每 1 小时"),
                        (6, "每 6 小时"),
                        (12, "每 12 小时"),
                        (24, "每 24 小时"),
                    ],
                    u.check_interval_hours,
                    Edit::Interval,
                    true,
                ))
                .child(self.switch(
                    "更新就绪弹窗通知",
                    "",
                    u.notify_popup,
                    Edit::Notify(!u.notify_popup),
                ))
                .child(self.choice(
                    "下载线路",
                    "",
                    &[
                        (ReleaseRouteMode::Smart, "智能优选"),
                        (ReleaseRouteMode::Cnb, "CNB 国内源"),
                        (ReleaseRouteMode::Github, "GitHub 国际源"),
                    ],
                    u.route_mode,
                    Edit::Source,
                    true,
                ));
            c = c.child(self.group("更新偏好")).child(preferences);
        }
        let mut more = self.glass_group().child(self.field(
            "配置目录",
            "",
            self.button("打开目录", Cmd::OpenConfigDirectory),
        ));
        for page in [Page::Announcements, Page::Support, Page::Licenses] {
            let badge = if page == Page::Announcements && d.announcements_view.unread_count > 0 {
                format!("{} 条未读", d.announcements_view.unread_count)
            } else {
                String::new()
            };
            let link = self
                .interactive(
                    page.title(),
                    Action::Page(page),
                    transparent_black(),
                    transparent_black(),
                    true,
                )
                .map(|el| self.glass_row(el, false))
                .flex()
                .items_center()
                .h(px(ROW - 8.))
                .rounded(px(ROW_RADIUS))
                .my(px(space::XS))
                .mx(px(-space::SM))
                .px(px(space::SM - 1.))
                .gap(px(space::SM))
                .child(self.nav_icon(page, 0.))
                .child(self.text(page.title()))
                .child(self.spacer())
                .child(self.note(badge))
                .child(glyph("right", 16., self.t.muted));
            let section = self.section();
            #[cfg(test)]
            let section = section.on_children_prepainted(move |bounds, _, _| {
                if let Some(b) = bounds.first() {
                    crate::tests::record_trigger(page.title(), *b);
                }
            });
            more = more.child(section.child(link));
        }
        c.child(self.group("更多")).child(more)
    }
    fn support(&self) -> Div {
        // Keep the shop and the two codes on the same edges, even in a maximized window.
        const WIDTH: f32 = 420.;
        // At a 380 DIP viewport both codes still need at least 128 DIP.
        let tight = self.width < 420.;
        let padding = if tight { space::SM } else { space::LG };
        let inset = if self.slim { space::SM } else { space::MD };
        let t = self.t;
        let mut codes =
            row()
                .w_full()
                .justify_center()
                .gap(px(if tight { space::SM } else { space::LG }));
        for (name, code) in ["微信支付", "支付宝"].into_iter().zip(&self.p.codes) {
            if let Some(image) = code {
                codes = codes.child(
                    col()
                        .debug_selector(|| name.to_owned())
                        .flex_1()
                        .child(
                            div()
                                .w_full()
                                .aspect_ratio(1.)
                                .bg(white())
                                .rounded(px(ROW_RADIUS))
                                .shadow(vec![
                                    BoxShadow::new(px(0.), px(1.), black().opacity(0.08))
                                        .blur_radius(px(3.)),
                                ])
                                .p(px(inset))
                                .child(
                                    img(image.clone())
                                        .size_full()
                                        .object_fit(ObjectFit::Contain),
                                ),
                        )
                        .child(row().justify_center().h(px(38.)).child(self.text(name))),
                );
            }
        }
        let store = self
            .interactive(
                "打开 Microsoft Store 商店页面",
                Cmd::OpenMicrosoftStore,
                transparent_black(),
                t.accent.opacity(0.09),
                true,
            )
            .map(|el| self.glass_row(el, false))
            .role(Role::Link)
            .debug_selector(|| "support-store".to_owned())
            .flex()
            .items_center()
            .gap(px(space::MD))
            .rounded(px(ROW_RADIUS))
            .py(px(space::MD))
            .px(px(space::SM))
            .child(glyph("store", 24., t.muted))
            .child(
                col()
                    .flex_1()
                    .gap(px(space::XS))
                    .child(
                        self.text("Microsoft Store")
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(self.note(if self.d.store {
                        "当前版本由商店自动更新。"
                    } else {
                        "通过商店安装，自动获取更新。"
                    })),
            )
            .child(glyph("external", 18., t.accent));
        self.section()
            .items_center()
            .child(
                self.destination(
                    "自愿赞赏",
                    self.section().items_center().child(
                        self.note("Glide-Dock 始终免费开源，赞赏完全自愿。")
                            .text_center(),
                    ),
                ),
            )
            .child(
                self.glass_surface()
                    .max_w(px(WIDTH + 2. * padding + 2.))
                    .mt(px(space::XL))
                    .px(px(padding))
                    .pt(px(padding))
                    .pb(px(space::SM))
                    .child(codes)
                    .child(
                        self.destination(
                            "Microsoft Store",
                            self.section()
                                .border_t_1()
                                .border_color(self.hairline())
                                .pt(px(space::SM))
                                .child(store),
                        ),
                    ),
            )
    }
    fn licenses(&self) -> Div {
        let title = self
            .section()
            .child(self.note("Glide-Dock  ·  MIT OR Apache-2.0"))
            .child(
                self.destination(
                    if self.p.tab == 1 {
                        "字体授权"
                    } else {
                        "开源许可"
                    },
                    self.tabs(&["开源组件", "字体授权"], false)
                        .my(px(space::LG)),
                ),
            );
        let mut notices = self.glass_group();
        for &(name, version, license, description, url) in crate::licenses::NOTICES
            .iter()
            .filter(|(_, version, ..)| (self.p.tab == 1) == version.contains("字体"))
        {
            notices = notices.child(
                col()
                    .gap(px(space::XS))
                    .py(px(space::MD))
                    .child(
                        self.text(format!("{name}  ·  {version}"))
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(self.note(license))
                    .child(self.note(description))
                    .child(label(url, DETAIL, self.t.accent)),
            )
        }
        title.child(notices)
    }
}
