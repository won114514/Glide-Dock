//! Views for the five auxiliary windows and the announcement inbox.
use crate::{
    assets::glyph,
    components::{Style, Ui, actions, col, label, row},
    material::Overlay,
    native::Picker,
    panel::{Action, Kind},
    settings::Edit,
    theme::*,
};
use dock_core::{
    IconOrigin,
    fonts::format_byte_size,
    settings_ipc::{AnnouncementViewItem, NoticeKind, SettingsCommand as Cmd, SettingsUpdateView},
};
use gpui::{prelude::*, *};

fn update_metadata(u: &SettingsUpdateView) -> String {
    let version = format!("v{} → v{}", u.current_version, u.latest_version);
    let size = format_byte_size(u.installer_size);
    [version.as_str(), u.source.as_str(), size.as_str()]
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
        // The full-width closing bracket already includes a trailing half space.
        .replace("） ·", "）·")
}

fn update_description(u: &SettingsUpdateView) -> &str {
    // The host also uses this status on About, which has no discovery heading.
    if u.status == format!("发现新版本 v{}，可在更新窗口中下载安装。", u.latest_version)
    {
        "可在此下载并安装更新。"
    } else {
        &u.status
    }
}

impl Ui<'_, '_> {
    pub fn auxiliary(&self) -> Div {
        match self.p.kind {
            Kind::Fonts => self.fonts(),
            Kind::Icons => self.icons(),
            Kind::Update => self.update(),
            Kind::Announcement => self.announcement_dialog(),
            Kind::Notice => self.notice(),
            Kind::Settings => self.settings(),
        }
    }
    fn tools(&self, controls: Div) -> Div {
        actions()
            .justify_between()
            .gap(px(space::TOOLBAR))
            .mb(px(space::TOOLBAR))
            .child(controls)
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(232.))
                    .when(self.width < 500., |search| search.w_full())
                    .child(self.search()),
            )
    }
    fn fonts(&self) -> Div {
        let d = self.d;
        let f = &d.font_manage;
        let ready = !f.busy;
        let details = [
            f.catalog_tag.as_str(),
            f.catalog_source.as_str(),
            if f.requires_uac {
                "写入需要管理员授权"
            } else {
                ""
            },
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("  ·  ");
        let commands = actions()
            .child(self.btn("导入本地字体", Style::Primary, Picker::Fonts, ready))
            .child(self.btn(
                if f.catalog_loading {
                    "正在刷新…"
                } else {
                    "刷新目录"
                },
                Style::Plain,
                Cmd::RefreshFontCatalog,
                !f.catalog_loading && ready,
            ))
            .child(self.button("字体目录", Cmd::OpenFontsDirectory));
        let mut c = self
            .section()
            .child(self.tools(self.tabs(&["全部", "已安装", "云端"], true)))
            .child(
                actions()
                    .justify_between()
                    .child(commands)
                    .when(!details.is_empty(), |row| row.child(self.note(details))),
            );
        for (message, error) in [
            (&f.catalog_error, true),
            (&f.error, true),
            (&f.status, false),
        ] {
            if !message.is_empty() {
                c = c.child(self.status(message, error).mt(px(space::SM)))
            }
        }
        if f.busy {
            c = c.child(
                actions()
                    .my(px(space::MD))
                    .child(div().flex_1().child(self.meter(f.progress)))
                    .child(self.btn("取消", Style::Plain, Cmd::CancelFontManage, f.can_cancel)),
            )
        }
        let query = self.query.trim().to_lowercase();
        let mut count = 0;
        let mut list = self.glass_group().mt(px(space::LG));
        for font in &d.available_fonts {
            if self.p.filter == 1 && !font.installed || self.p.filter == 2 && font.installed {
                continue;
            }
            if ![&font.name, &font.family, &font.id]
                .iter()
                .any(|x| x.to_lowercase().contains(&query))
            {
                continue;
            }
            count += 1;
            let selected = self.p.selected.contains(&font.id);
            let size = if font.installed {
                font.total_bytes
            } else {
                font.archive_bytes
            };
            let detail = format!(
                "{}  ·  {}  ·  {}  {}",
                font.language.badge(),
                if font.local {
                    "本地"
                } else if font.installed {
                    "已安装"
                } else if font.bundled {
                    "推荐"
                } else {
                    "云端"
                },
                format_byte_size(size),
                font.license
            );
            let check = self
                .interactive(
                    format!("选择 {}", font.name),
                    Action::SelectFont(font.id.clone()),
                    transparent_black(),
                    transparent_black(),
                    ready,
                )
                .map(|el| self.glass_button(el, Style::Plain, ready, selected))
                .role(Role::CheckBox)
                .aria_toggled(if selected {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .size(px(23.))
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |b| b.child(glyph("tick", 16., self.t.accent)));
            let button = if font.installed {
                self.btn(
                    "移除",
                    Style::Danger,
                    Action::Confirm(
                        "移除这套字体？",
                        "正在使用的字体会切换回系统默认。",
                        Cmd::RemoveFont(font.id.clone()),
                    ),
                    ready,
                )
            } else {
                self.btn(
                    "安装",
                    Style::Plain,
                    Cmd::DownloadFont(font.id.clone()),
                    ready,
                )
            };
            list = list.child(
                row()
                    .flex_shrink_0()
                    .gap(px(if self.slim { space::SM } else { space::MD }))
                    .min_h(px(66.))
                    .py(px(space::ROW_PAD))
                    .child(check)
                    .child(
                        col()
                            .flex_1()
                            .gap(px(space::XS))
                            .child(self.text(font.name.clone()))
                            .child(self.note(detail)),
                    )
                    .child(button),
            )
        }
        if count == 0 {
            list = list.child(
                self.note(if f.catalog_loading {
                    "正在加载字体目录…"
                } else {
                    "没有符合条件的字体"
                })
                .my(px(space::LG)),
            )
        }
        c = c.child(list);
        if !self.p.selected.is_empty() {
            c = c.child(div().h(px(if self.slim { 144. } else { 76. })))
        }
        c
    }
    pub fn batch(&self) -> Div {
        let mut install = vec![];
        let mut remove = vec![];
        let mut size = 0u64;
        for f in &self.d.available_fonts {
            if !self.p.selected.contains(&f.id) {
                continue;
            }
            if f.installed {
                remove.push(f.id.clone())
            } else {
                size = size.saturating_add(f.archive_bytes);
                install.push(f.id.clone())
            }
        }
        let ready = !self.d.font_manage.busy;
        let t = self.t;
        let bar = actions()
            .absolute()
            .bottom(px(space::MD))
            .left(px(self.auxiliary_inset()))
            .right(px(self.auxiliary_inset()))
            .block_mouse_except_scroll()
            .px(px(self.card_pad()))
            .py(px(space::MD))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, w, _| Overlay::Toast.paint(w, bounds, t, 1.),
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(self.note(format!("已选择 {} 套", install.len() + remove.len())))
            .child(self.spacer())
            .child(self.btn("清空", Style::Quiet, Action::ClearFonts, ready))
            .when(!remove.is_empty(), |c| {
                c.child(self.btn(
                    format!("批量移除 ({})", remove.len()),
                    Style::Danger,
                    Action::Confirm(
                        "移除已选的本地字体？",
                        "选中的已安装字体将被移除，正在使用的字体会切换回系统默认。",
                        Cmd::RemoveFonts(remove),
                    ),
                    ready,
                ))
            });
        if install.is_empty() {
            return bar;
        }
        #[cfg(test)]
        let bar = bar.on_children_prepainted(|rows, _, _| {
            if let Some(bounds) = rows.last() {
                crate::tests::record_trigger("batch-install", *bounds);
            }
        });
        bar.child(
            self.btn(
                format!("安装 {} 套 · {}", install.len(), format_byte_size(size)),
                Style::Primary,
                Cmd::DownloadFonts(install),
                ready,
            )
            .debug_selector(|| "batch-install".into()),
        )
    }
    fn thumb(&self, path: &str, logical: f32) -> Div {
        let t = self.t;
        let size = (logical * self.w.scale_factor()).round().max(1.) as u32;
        let key = (path.to_owned(), size);
        let mut map = self.p.images.borrow_mut();
        if !path.is_empty() && !map.contains_key(&key) && map.len() < 512 && !self.state.dev {
            map.insert(key.clone(), None);
            self.p.pending.borrow_mut().push(key.clone());
        }
        let mut box_ = row().justify_center().flex_shrink_0().size(px(logical));
        if let Some(Some(texture)) = map.get(&key) {
            box_ = box_.child(
                img(texture.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
        } else {
            box_ = box_.child(glyph("icons", logical * 0.72, t.muted))
        }
        box_
    }
    fn pack_action(&self, id: &str, active: bool, ready: bool) -> AnyElement {
        if active {
            return row()
                .id(self.id())
                .role(Role::Status)
                .aria_label("使用中")
                .gap(px(space::XS))
                .child(glyph("tick", BODY, self.t.good))
                .child(label("使用中", DETAIL, self.t.good).font_weight(FontWeight::SEMIBOLD))
                .into_any_element();
        }
        self.btn(
            if id.is_empty() {
                "恢复默认"
            } else {
                "应用"
            },
            Style::Plain,
            Cmd::ApplyIconPack(id.to_owned()),
            ready,
        )
        .into_any_element()
    }

    fn icons(&self) -> Div {
        let d = self.d;
        let m = &d.icon_manage;
        let query = self.query.trim().to_lowercase();
        let ready = !m.busy;
        if let Some(pick) = &self.p.picker {
            const PAGE_SIZE: usize = 80;
            let matched = pick
                .entries
                .iter()
                .filter(|(name, _)| name.to_lowercase().contains(&query))
                .collect::<Vec<_>>();
            let pages = matched.len().div_ceil(PAGE_SIZE);
            let page = self.p.grid_page.min(pages.saturating_sub(1));
            let mut c = self
                .section()
                .child(
                    self.tools(
                        row()
                            .min_w_0()
                            .gap(px(space::SM))
                            .child(self.picker_back())
                            .child(
                                self.text(format!("为「{}」选择图标", pick.name))
                                    .min_w_0()
                                    .font_weight(FontWeight::SEMIBOLD),
                            ),
                    ),
                )
                .child(self.note(if pick.pending {
                    "正在读取图标包…".to_owned()
                } else if pages == 0 {
                    "没有符合条件的图标".to_owned()
                } else {
                    format!(
                        "共 {} 项   ·   第 {} / {} 页",
                        matched.len(),
                        page + 1,
                        pages
                    )
                }));
            let columns = ((self.width.min(CONTENT) - 60.) / 94.)
                .floor()
                .clamp(3., 8.) as u16;
            let mut grid = div().grid().grid_cols(columns).w_full().gap(px(space::XS));
            for (name, path) in matched.iter().skip(page * PAGE_SIZE).take(PAGE_SIZE) {
                let text = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                grid = grid.child(
                    self.interactive(
                        name.clone(),
                        Action::SetIcon(name.clone()),
                        transparent_black(),
                        transparent_black(),
                        ready,
                    )
                    .map(|el| self.glass_row(el, false))
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .gap(px(space::SM))
                    .h(px(86.))
                    .child(self.thumb(&path.to_string_lossy(), 36.))
                    .child(self.note(text).truncate().max_w_full()),
                )
            }
            if !matched.is_empty() {
                c = c.child(
                    self.glass_surface()
                        .mt(px(space::MD))
                        .p(px(space::SM))
                        .child(grid),
                );
            }
            if pages > 1 {
                c = c.child(
                    actions()
                        .mt(px(space::MD))
                        .justify_end()
                        .child(self.btn(
                            "上一页",
                            Style::Plain,
                            Action::GridPage(page.saturating_sub(1)),
                            page > 0,
                        ))
                        .child(self.btn(
                            "下一页",
                            Style::Plain,
                            Action::GridPage(page + 1),
                            page + 1 < pages,
                        )),
                )
            }
            return c;
        }
        let mut c = self
            .section()
            .child(self.tools(self.tabs(&["图标包", "应用图标"], false)));
        for (s, error) in [(&m.error, true), (&m.status, false)] {
            if !s.is_empty() {
                c = c.child(self.status(s, error).mb(px(space::SM)))
            }
        }
        if self.p.tab == 0 {
            c = c.child(
                actions()
                    .child(self.btn("导入 ZIP", Style::Primary, Picker::PackZip, ready))
                    .child(self.btn("导入文件夹", Style::Plain, Picker::PackFolder, ready))
                    .child(self.btn("刷新", Style::Plain, Cmd::RefreshIconPacks, ready))
                    .child(self.button("打开图标目录", Cmd::OpenIconsDirectory)),
            );
            let mut packs = self.glass_group().mt(px(space::LG)).child(self.field(
                "程序默认图标",
                "",
                self.pack_action("", m.active_pack_id.is_empty(), ready),
            ));
            let mut count = 0;
            for pack in &d.icon_packs {
                if ![&pack.name, &pack.id, &pack.author]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
                {
                    continue;
                }
                count += 1;
                let mut details = col()
                    .when(!self.slim, |details| details.flex_1())
                    .when(self.slim, |details| details.w_full())
                    .gap(px(space::XS))
                    .child(
                        self.text(pack.name.clone())
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(self.note(format!(
                        "{} 个图标   ·   匹配 {}/{}   ·   {}   {}",
                        pack.icon_count,
                        pack.matched_count,
                        pack.total_matchable,
                        pack.author,
                        pack.license
                    )));
                if !pack.description.is_empty() {
                    details = details.child(self.note(pack.description.clone()))
                }
                packs = packs.child(
                    row()
                        .gap(px(space::MD))
                        .py(px(space::MD))
                        .flex_shrink_0()
                        .when(self.slim, |r| r.flex_col().items_start())
                        .child(details)
                        .child(
                            actions()
                                .child(self.pack_action(&pack.id, pack.active, ready))
                                .child(self.btn(
                                    "删除",
                                    Style::Danger,
                                    Action::Confirm(
                                        "删除图标包？",
                                        "图标包将从本地移除，使用此包的应用将恢复默认图标。",
                                        Cmd::DeleteIconPack(pack.id.clone()),
                                    ),
                                    ready,
                                )),
                        ),
                )
            }
            if count == 0 {
                packs = packs.child(
                    self.note("没有匹配的图标包，可导入 ZIP 或本地文件夹。")
                        .my(px(space::LG)),
                )
            }
            c = c.child(packs);
        } else {
            c = c.child(
                actions()
                    .justify_between()
                    .child(self.tabs(&["全部", "未匹配", "自定义"], true))
                    .child(self.btn(
                        "重置所有自定义图标",
                        Style::Danger,
                        Action::Confirm(
                            "重置所有自定义图标？",
                            "手动更换的图标将恢复为自动匹配结果或程序默认图标。",
                            Cmd::ResetAllCustomIcons,
                        ),
                        ready,
                    )),
            );
            let mut count = 0;
            let mut items = self.glass_group().mt(px(space::LG));
            for item in &d.dock_item_icons {
                let custom = matches!(item.origin, IconOrigin::CustomFile | IconOrigin::PackManual);
                if (self.p.filter == 1 && !item.unmatched) || (self.p.filter == 2 && !custom) {
                    continue;
                }
                if ![&item.display_name, &item.target_summary]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
                {
                    continue;
                }
                count += 1;
                let status = match item.origin {
                    IconOrigin::CustomFile => "本地文件",
                    IconOrigin::PackManual => "手动指定",
                    IconOrigin::PackAuto => "自动匹配",
                    IconOrigin::Default if item.unmatched => "未匹配",
                    _ => "默认",
                };
                let detail = row()
                    .gap(px(space::MD))
                    .min_w_0()
                    .when(!self.slim, |el| el.flex_1())
                    .when(self.slim, |el| el.w_full())
                    .child(self.thumb(&item.resolved_icon_path, 32.))
                    .child(
                        col()
                            .flex_1()
                            .gap(px(space::XS))
                            .child(self.text(item.display_name.clone()).truncate())
                            .child(
                                self.note(format!("{status}  ·  {}", item.target_summary))
                                    .truncate(),
                            ),
                    );
                items = items.child(
                    row()
                        .py(px(space::MD))
                        .gap(px(space::SM))
                        .flex_shrink_0()
                        .when(self.slim, |r| r.flex_col().items_start())
                        .child(detail)
                        .child(
                            actions()
                                .when(!m.active_pack_id.is_empty(), |r| {
                                    r.child(self.btn(
                                        "从包挑图",
                                        Style::Plain,
                                        Action::ChooseIcon(item.id, item.display_name.clone()),
                                        ready,
                                    ))
                                })
                                .child(self.btn(
                                    "更换图标",
                                    Style::Plain,
                                    Picker::Icon(item.id),
                                    ready,
                                ))
                                .when(custom, |r| {
                                    r.child(self.btn(
                                        "恢复",
                                        Style::Quiet,
                                        Cmd::ResetItemIcon(item.id),
                                        ready,
                                    ))
                                }),
                        ),
                )
            }
            if count == 0 {
                items = items.child(self.note("没有符合条件的 Dock 条目。").my(px(space::LG)))
            }
            c = c.child(items);
        }
        c
    }
    fn update(&self) -> Div {
        let u = &self.d.update_view;
        let title = if u.launching {
            "正在启动安装程序…"
        } else if u.ready {
            "更新已就绪"
        } else if u.downloading {
            "正在下载更新"
        } else if u.has_partial {
            "下载已暂停"
        } else {
            "发现新版本"
        };
        let mut summary = self
            .glass_surface()
            .py(px(space::MD))
            .gap(px(space::SM))
            .child(self.note(update_metadata(u)))
            .when(!u.status.is_empty(), |el| {
                el.child(label(
                    update_description(u).to_owned(),
                    BODY,
                    if u.ready { self.t.good } else { self.t.fg },
                ))
            });
        if !u.error.is_empty() {
            summary = summary.child(self.status(&u.error, true))
        }
        if u.downloading || u.has_partial || u.ready {
            summary = summary.child(self.meter(u.progress))
        }
        if !u.launching {
            let buttons = actions().justify_end().mt(px(space::XS));
            let buttons = if u.ready {
                buttons
                    .child(self.button("稍后再说", Action::Close))
                    .child(self.primary("立即安装", Cmd::InstallUpdate))
            } else if u.downloading {
                buttons
                    .child(self.btn(
                        "取消下载",
                        Style::Plain,
                        Cmd::CancelUpdateDownload,
                        u.can_cancel,
                    ))
                    .child(self.primary("后台下载", Action::Close))
            } else {
                buttons
                    .child(self.button("暂不更新", Action::Close))
                    .child(self.primary(
                        if u.has_partial {
                            "继续下载"
                        } else {
                            "下载更新"
                        },
                        Cmd::DownloadUpdate,
                    ))
            };
            summary = summary.child(buttons);
        }
        let release_link = |name: &'static str, cmd| {
            self.btn(name, Style::Quiet, cmd, true)
                .role(Role::Link)
                .text_color(self.t.accent)
                .gap(px(space::XS))
                .child(glyph("external", 14., self.t.accent))
        };
        let notes = self
            .glass_group()
            .child(
                self.text(if u.release_notes.is_empty() {
                    "更新内容请查看发布页。".into()
                } else {
                    u.release_notes.clone()
                })
                .py(px(space::MD)),
            )
            .child(
                actions()
                    .py(px(space::XS))
                    .child(release_link("CNB 发布页", Cmd::OpenCnbReleases))
                    .child(release_link("GitHub 发布页", Cmd::OpenGithubReleases)),
            );
        self.section()
            .child(self.title(title))
            .child(summary)
            .child(self.group("更新说明"))
            .child(notes)
    }
    fn article(&self, item: &AnnouncementViewItem, dialog: bool) -> Div {
        let t = self.t;
        let mut buttons = actions();
        let level = if matches!(item.level.as_str(), "critical" | "warning") {
            t.danger
        } else {
            t.accent
        };
        let mut body = if dialog { self.glass_surface() } else { col() }
            .py(px(space::LG))
            .gap(px(space::SM))
            .flex_shrink_0()
            .when(!dialog, |r| {
                r.border_t_1()
                    .border_color(self.hairline())
                    .mt(px(space::MD))
            })
            .child(
                actions()
                    .child(label(item.level_label.clone(), DETAIL, level))
                    .when(item.pinned, |r| r.child(self.note("置顶")))
                    .when(item.unread, |r| {
                        r.when(!dialog, |el| {
                            el.child(div().size(px(5.)).rounded_full().bg(level))
                        })
                        .child(label("未读", DETAIL, t.accent))
                    })
                    .child(self.note(format!(
                        "{}   {}   {}",
                        item.category_label, item.published_text, item.version_range_text
                    ))),
            )
            .child(
                label(
                    item.title.clone(),
                    if dialog { COMPACT_TITLE } else { SUBTITLE },
                    t.fg,
                )
                .font_weight(FontWeight::SEMIBOLD),
            );
        if !item.expires_text.is_empty() {
            body = body.child(self.note(format!("有效期至 {}", item.expires_text)))
        }
        if !item.summary.is_empty() {
            body = body.child(self.note(item.summary.clone()))
        }
        // Keep line breaks within paragraphs. Blank lines use the stack's gap.
        for paragraph in item.body.replace("\r\n", "\n").split("\n\n") {
            let paragraph = paragraph.trim_matches('\n');
            if !paragraph.trim().is_empty() {
                body = body.child(self.text(paragraph.to_owned()));
            }
        }
        if dialog {
            buttons = buttons
                .justify_end()
                .mt(px(space::SM))
                .pt(px(space::MD))
                .border_t_1()
                .border_color(self.hairline())
                .child(self.button(
                    "不再提醒",
                    Action::Announcement(Cmd::DismissAnnouncement(item.id.clone())),
                ))
                .child(self.button(
                    "明天提醒",
                    Action::Announcement(Cmd::SnoozeAnnouncement {
                        id: item.id.clone(),
                        hours: 24,
                    }),
                ))
                .child(self.button("关闭", Action::Close))
        } else {
            buttons = buttons.mt(px(space::SM)).when(item.unread, |row| {
                row.child(self.button("标为已读", Cmd::MarkAnnouncementRead(item.id.clone())))
            });
        }
        let action = item.has_action && !item.action_label.is_empty();
        if action {
            let cmd = Cmd::TriggerAnnouncementAction(item.id.clone());
            buttons = buttons.child(self.primary(
                item.action_label.clone(),
                if dialog {
                    Action::Announcement(cmd)
                } else {
                    Action::Send(cmd)
                },
            ))
        }
        body.when(dialog || item.unread || action, |el| el.child(buttons))
    }
    pub fn announcements(&self) -> Div {
        let a = &self.d.announcements_view;
        let preferences = self
            .glass_group()
            .child(self.switch("自动接收官方公告", "", a.enabled, Edit::Receive(!a.enabled)))
            .child(self.field(
                "重要公告弹窗提醒",
                "",
                self.toggle(
                    "重要公告弹窗提醒",
                    a.popup_enabled,
                    Edit::Popup(!a.popup_enabled),
                    a.enabled,
                ),
            ));
        let mut inbox = self.glass_surface().pt(px(space::MD)).child(
            actions()
                .justify_between()
                .child(self.tabs(&["全部", "未读", "重要"], true))
                .child(
                    actions()
                        .child(self.btn(
                            "全部标为已读",
                            Style::Plain,
                            Cmd::MarkAllAnnouncementsRead,
                            a.unread_count > 0,
                        ))
                        .child(self.btn(
                            if a.checking {
                                "正在刷新…"
                            } else {
                                "刷新公告"
                            },
                            Style::Plain,
                            Cmd::RefreshAnnouncements,
                            !a.checking,
                        )),
                ),
        );
        let details = [
            a.source.as_str(),
            a.last_check_text.as_str(),
            a.status.as_str(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("  ·  ");
        if !details.is_empty() {
            inbox = inbox.child(self.note(details).mt(px(space::SM)))
        }
        if !a.error.is_empty() {
            inbox = inbox.child(self.status(&a.error, true).mt(px(space::SM)))
        }
        let mut items = a
            .items
            .iter()
            .filter(|item| match self.p.filter {
                1 => item.unread,
                2 => matches!(item.level.as_str(), "critical" | "warning"),
                _ => true,
            })
            .peekable();
        if items.peek().is_none() {
            inbox = inbox.child(
                self.note(if a.checking {
                    "正在同步公告…"
                } else {
                    "暂无符合条件的公告"
                })
                .my(px(space::LG)),
            );
        }
        for item in items {
            inbox = inbox.child(self.article(item, false));
        }
        self.section()
            .child(self.heading("接收偏好"))
            .child(preferences)
            .child(self.group("公告列表"))
            .child(inbox)
    }
    fn announcement_dialog(&self) -> Div {
        self.d.popup_announcement.as_ref().map_or_else(
            || {
                self.glass_surface()
                    .py(px(space::LG))
                    .child(self.note("暂无公告"))
            },
            |i| self.article(i, true),
        )
    }
    fn notice(&self) -> Div {
        if self.state.notice == NoticeKind::ElevatedWarning {
            return self.elevated_warning();
        }
        let c = self.section().child(
            row()
                .mb(px(space::MD))
                .gap(px(space::SM))
                .child(glyph("warning", 23., self.t.danger))
                .child(
                    self.title("建议开启内置管理员审批模式")
                        .min_w_0()
                        .flex_1()
                        .mb_0(),
                ),
        );
        let intro = "当前使用 Windows 内置 Administrator 账户。未开启管理员批准模式时，资源管理器可能无法向 Dock 拖放文件。";
        let policy = "打开「本地策略 → 安全选项」，启用「用户账户控制：用于内置管理员账户的管理员批准模式」，并确认「以管理员批准模式运行所有管理员」也已启用。注销或重启后生效。";
        let command = r#"reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System" /v FilterAdministratorToken /t REG_DWORD /d 1 /f"#;
        let buttons = actions()
            .justify_end()
            .mt(px(space::LG))
            .child(self.button("打开本地安全策略", Cmd::OpenLocalSecurityPolicy))
            .child(self.button("复制命令", Cmd::CopyNoticeCommand))
            .child(self.primary("我知道了", Action::Close));
        let home = self
            .glass_group()
            .child(
                self.text("如果没有本地安全策略编辑器，可复制下方命令，在管理员终端中执行后重启。")
                    .py(px(space::ROW_PAD)),
            )
            .child(self.note(command).py(px(space::ROW_PAD)));
        c.child(self.text(intro))
            .child(self.group("使用本地安全策略"))
            .child(
                self.glass_surface()
                    .py(px(space::MD))
                    .child(self.text(policy)),
            )
            .child(self.group("Windows 家庭版"))
            .child(home)
            .when(!self.state.feedback.is_empty(), |el| {
                el.child(self.note(self.state.feedback.clone()).mt(px(space::SM)))
            })
            .child(buttons)
    }

    fn elevated_warning(&self) -> Div {
        let title = row()
            .gap(px(space::SM))
            .child(glyph("warning", 22., self.t.danger))
            .child(
                label("检测到管理员权限", DIALOG_TITLE, self.t.fg)
                    .font_weight(FontWeight::SEMIBOLD),
            );
        let footer = actions()
            .justify_end()
            .mt(px(space::LG))
            .pt(px(space::MD))
            .border_t_1()
            .border_color(self.hairline())
            .child(
                self.button("继续使用", Action::Close)
                    .debug_selector(|| "keep-running".into()),
            )
            .child(
                self.primary("退出 Glide-Dock", Cmd::QuitDock)
                    .debug_selector(|| "quit-dock".into()),
            );
        let message = "当前无法从资源管理器拖入文件。\n请退出 Glide-Dock，再以普通权限重新打开。";
        let hint = "若仍有提示，请取消快捷方式的「以管理员身份运行」。";
        self.glass_surface()
            .px(px(space::INSET))
            .pt(px(space::LG))
            .pb(px(space::LG))
            .child(title)
            .child(self.text(message).mt(px(space::SM)))
            .child(self.note(hint).mt(px(space::SM)))
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::{SettingsUpdateView, update_description, update_metadata};

    #[test]
    fn available_update_keeps_one_separator_and_preserves_other_statuses() {
        let mut u = SettingsUpdateView {
            current_version: "0.7.0".into(),
            latest_version: "0.7.1".into(),
            installer_size: 24_800_000,
            source: " CNB（36 ms）  ".into(),
            status: "发现新版本 v0.7.1，可在更新窗口中下载安装。".into(),
            ..Default::default()
        };
        assert_eq!(
            update_metadata(&u),
            "v0.7.0 → v0.7.1 · CNB（36 ms）· 23.7 MB"
        );
        assert_eq!(update_description(&u), "可在此下载并安装更新。");
        u.source = " ".into();
        u.status = "发现新版本 v0.7.1（已保留断点，可在更新窗口继续下载）。".into();
        assert_eq!(update_metadata(&u), "v0.7.0 → v0.7.1 · 23.7 MB");
        assert_eq!(update_description(&u), u.status);
    }
}
