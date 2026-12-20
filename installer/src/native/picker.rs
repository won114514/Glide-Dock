use super::*;

pub(super) fn language_id(language: dock_core::FontLanguage) -> i32 {
    match language {
        dock_core::FontLanguage::Zh => 1,
        dock_core::FontLanguage::En => 2,
        dock_core::FontLanguage::Both => 0,
    }
}
fn size(kib: i64) -> String {
    if kib <= 0 {
        String::new()
    } else if kib < 1024 {
        format!("{kib} KB")
    } else {
        format!("{:.1} MB", kib as f64 / 1024.)
    }
}
pub(super) fn font_meta(f: &dock_core::FontCatalogEntry) -> String {
    let mut meta = ["中英", "中文", "英文"][language_id(f.language) as usize].to_owned();
    if f.bundled {
        meta.push_str(" · 推荐")
    }
    if f.archive_bytes > 0 {
        meta.push_str(&format!(
            " · {}",
            size(f.archive_bytes.div_ceil(1024) as i64)
        ))
    }
    meta
}

fn matches(c: &Choice, filter: i32, query: &str) -> bool {
    (filter == 0 || c.language == 0 || c.language == filter)
        && (query.is_empty()
            || [&c.label, &c.key, &c.meta]
                .iter()
                .any(|field| field.to_lowercase().contains(query)))
}

pub(super) fn refresh(u: &Wizard) {
    let apps = u.get_apps();
    let fonts = u.get_fonts();
    u.set_app_count(apps.iter().filter(|a| a.selected).count() as i32);
    u.set_font_count(fonts.iter().filter(|f| f.selected).count() as i32);
    let kib = fonts
        .iter()
        .filter(|f| f.selected)
        .map(|f| i64::from(f.size_kib))
        .sum();
    u.set_size_text(if kib > 0 {
        format!("约 {}", size(kib)).into()
    } else {
        Default::default()
    });
    let (model, filter, q) = if u.get_tab() == 2 {
        (fonts, u.get_language(), u.get_font_search())
    } else {
        (apps, u.get_source(), u.get_app_search())
    };
    let query = q.trim().to_lowercase();
    let ids = model
        .iter()
        .enumerate()
        .filter(|(_, c)| matches(c, filter, &query))
        .map(|(i, _)| i as i32)
        .collect::<Vec<_>>();
    if !u.get_visible_ids().iter().eq(ids.iter().copied()) {
        u.set_visible_ids(rows(ids));
    }
}

const CLEAR: i32 = -1;
const VISIBLE: i32 = -2;
const RECOMMENDED: i32 = -3;
fn select(model: &slint::ModelRc<Choice>, visible: &slint::ModelRc<i32>, action: i32) {
    let change = |i: usize| {
        let Some(mut c) = model.row_data(i) else {
            return;
        };
        let selected = match action {
            CLEAR => false,
            VISIBLE => true,
            RECOMMENDED => c.selected || c.recommended,
            _ => !c.selected,
        };
        if c.selected != selected {
            c.selected = selected;
            model.set_row_data(i, c)
        }
    };
    match action {
        VISIBLE => visible.iter().for_each(|id| change(id as usize)),
        CLEAR | RECOMMENDED => (0..model.row_count()).for_each(change),
        i if i >= 0 => change(i as usize),
        _ => (),
    }
}

pub(super) fn bind_picker(ui: &Wizard) {
    let weak = ui.as_weak();
    ui.on_refresh(move || refresh(&weak.unwrap()));
    let weak = ui.as_weak();
    ui.on_select(move |action| {
        let u = weak.unwrap();
        let model = if u.get_tab() == 2 {
            u.get_fonts()
        } else {
            u.get_apps()
        };
        select(&model, &u.get_visible_ids(), action);
        refresh(&u);
    });
    let weak = ui.as_weak();
    ui.on_review(move || {
        let u = weak.unwrap();
        if !u.get_path_ok() || u.get_busy() || u.get_checking() {
            return;
        }
        summary(&u);
        u.set_page(2);
    });
}

fn selected_names(model: slint::ModelRc<Choice>, empty: &str, unit: &str, extra: &str) -> String {
    let names = model
        .iter()
        .filter(|row| row.selected)
        .map(|row| row.label.to_string())
        .collect::<Vec<_>>();
    if names.is_empty() {
        empty.into()
    } else {
        format!("{} {unit} {extra}  {}", names.len(), names.join("、"))
    }
}

pub(super) fn summary(u: &Wizard) {
    let mut list = Vec::new();
    let mut add = |name: &str, value: &str| {
        list.push(Detail {
            name: name.into(),
            value: value.into(),
            bad: false,
        })
    };
    if u.get_updating() || u.get_removing() {
        let mut details = location_rows(u);
        if u.get_updating() && !u.get_same_version() {
            details.push(Detail {
                name: "更新后保留".into(),
                value: "主题和启动设置、桌面快捷方式、Dock 条目及字体".into(),
                bad: false,
            });
        }
        u.set_summary(rows(details));
        return;
    }
    add("安装到", u.get_folder().trim());
    add(
        "安装范围",
        if u.get_scope() == 1 {
            "所有用户"
        } else {
            "当前账户"
        },
    );
    add(
        "颜色主题",
        ["跟随系统", "浅色", "深色"][u.get_theme() as usize],
    );
    add(
        "登录启动",
        if !u.get_startup() {
            "关闭"
        } else if u.get_method() == 0 {
            "计划任务"
        } else {
            "注册表"
        },
    );
    add(
        "桌面快捷方式",
        if u.get_desktop() {
            "创建"
        } else {
            "不创建"
        },
    );
    add(
        "加入 Dock",
        &selected_names(u.get_apps(), "暂不添加", "个", ""),
    );
    add(
        "下载字体",
        &selected_names(u.get_fonts(), "暂不下载", "套", &u.get_size_text()),
    );
    u.set_summary(rows(list));
}

#[cfg(debug_assertions)]
pub(super) fn preview(ui: &Wizard, page: &str) -> Result<(), String> {
    // Preview never registers an engine dispatch callback.
    ui.set_dark(std::env::var_os("GLIDE_PREVIEW_DARK").is_some());
    ui.set_motion(dock_platform_windows::system::animations_enabled());
    ui.set_version(format!("v{}", env!("CARGO_PKG_VERSION")).into());
    ui.set_installed("0.6.6".into());
    ui.set_folder(r"C:\Users\Example\AppData\Local\Glide-Dock".into());
    ui.set_checks(rows(vec![
        Detail {
            name: "系统兼容性".into(),
            value: "Windows 10 1809 或更高版本，64 位系统。".into(),
            bad: false,
        },
        Detail {
            name: "安装文件".into(),
            value: "程序文件可读取，共 82 个文件（29.7 MiB）。".into(),
            bad: false,
        },
    ]));
    ui.set_apps(rows(
        [
            "文件资源管理器",
            "Microsoft Edge",
            "记事本",
            "计算器",
            "画图",
            "Windows 终端",
            "设置",
            "截图工具",
            "任务管理器",
            "照片",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, name)| Choice {
            label: name.into(),
            meta: if i % 3 == 0 {
                "当前账户桌面"
            } else {
                "开始菜单"
            }
            .into(),
            fallback: name.chars().take(1).collect::<String>().into(),
            language: if i % 3 == 0 { 2 } else { 1 },
            selected: i == 1 || i == 3,
            ..Default::default()
        })
        .collect(),
    ));
    ui.set_fonts(rows(
        [
            "思源黑体",
            "Inter",
            "霞鹜文楷",
            "Roboto",
            "思源宋体",
            "JetBrains Mono",
            "更纱黑体",
            "Noto Sans",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, name)| Choice {
            label: name.into(),
            meta: if i % 2 == 0 {
                "中文 · 12 MB"
            } else {
                "英文 · 推荐 · 512 KB"
            }
            .into(),
            language: 1 + (i % 2) as i32,
            size_kib: if i % 2 == 0 { 12288 } else { 512 },
            selected: i < 2,
            recommended: i % 2 == 1,
            ..Default::default()
        })
        .collect(),
    ));
    ui.set_request(1);
    ui.set_catalog("示例目录 · v1".into());
    ui.set_valid(true);
    ui.set_ready(page != "initial");
    ui.set_path_ok(true);
    ui.set_capacity("此位置可以安装。   可用空间 128 GB".into());
    ui.set_updating(page == "update");
    ui.set_removing(page == "uninstall" || page == "confirm");
    ui.set_confirming(page == "confirm");
    ui.set_page(match page {
        "1" | "apps" | "fonts" | "scan" | "cloud" | "catalog-pending" => 1,
        "2" | "failed" => 2,
        _ => 0,
    });
    ui.set_tab(match page {
        "apps" | "scan" => 1,
        "fonts" | "cloud" | "catalog-pending" => 2,
        _ => 0,
    });
    let sequence = matches!(
        page,
        "transition" | "remove-transition" | "update-transition" | "warning"
    );
    if page == "remove-transition" {
        ui.set_removing(true);
    }
    if page == "update-transition" {
        ui.set_updating(true);
    }
    ui.set_busy(matches!(page, "progress" | "pending") || sequence);
    ui.set_done(page == "done");
    ui.set_failed(page == "failed");
    ui.set_progress(if ui.get_done() { 100. } else { 58. });
    if page == "pending" {
        ui.set_progress(0.);
    }
    if page == "catalog-pending" {
        ui.set_fonts(rows(vec![]));
        ui.set_loading(true);
    }
    ui.set_status(
        match page {
            "progress" => "内部文件路径不应出现在进度界面",
            "done" => "安装已完成。",
            "failed" => "安装未完成，已还原原有文件。",
            _ => "",
        }
        .into(),
    );
    bind_picker(ui);
    bind_documents(ui);
    if page == "scan" {
        load_apps(ui, engine::scan_installed_apps());
    }
    if page == "cloud" {
        ui.set_fonts(rows(Vec::new()));
        bind_catalog(ui);
        ui.invoke_fetch();
    }
    refresh(ui);
    summary(ui);
    let weak = ui.as_weak();
    let keep_checking = page == "checking";
    ui.on_validate(move || {
        if keep_checking {
            return;
        }
        let u = weak.unwrap();
        u.set_checking(false);
        u.set_path_ok(true);
    });
    let weak = ui.as_weak();
    ui.on_cancel(move || {
        let _ = weak.unwrap().hide();
    });
    let weak = ui.as_weak();
    ui.on_advance(move || {
        let u = weak.unwrap();
        u.set_confirming(false);
        u.set_status("只读预览，未执行操作。".into());
    });
    if page == "legal" {
        ui.invoke_legal(0);
    }
    show_and_configure(ui)?;
    if ui.get_busy() || ui.get_done() {
        let weak = ui.as_weak();
        Timer::single_shot(Duration::from_millis(90), move || {
            if let Some(u) = weak.upgrade() {
                resize(&u, true);
            }
        });
    }
    if sequence {
        let weak = ui.as_weak();
        let warning = page == "warning";
        Timer::single_shot(Duration::from_millis(1400), move || {
            let Some(u) = weak.upgrade() else { return };
            if warning {
                u.set_has_feedback(true);
                u.set_status("部分可选字体未下载，可稍后在设置中重试。".into());
            }
            let weak = u.as_weak();
            let timer = std::rc::Rc::new(Timer::default());
            let mut last = Instant::now();
            timer
                .clone()
                .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                    let Some(u) = weak.upgrade() else {
                        timer.stop();
                        return;
                    };
                    let next = smooth(
                        u.get_progress(),
                        100.,
                        true,
                        u.get_motion(),
                        last.elapsed().as_secs_f32(),
                    );
                    last = Instant::now();
                    u.set_progress(next);
                    if next >= 100. {
                        timer.stop();
                        finish_stage(&u, false);
                    }
                });
        });
    }
    slint::run_event_loop().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn visible_selection_preserves_other_filters_and_recommendations_are_additive() {
        let items = rows(vec![
            Choice {
                selected: true,
                ..Default::default()
            },
            Choice::default(),
            Choice {
                recommended: true,
                ..Default::default()
            },
        ]);
        let visible = rows(vec![1]);
        select(&items, &visible, VISIBLE);
        assert_eq!(
            items.iter().map(|r| r.selected).collect::<Vec<_>>(),
            [true, true, false]
        );
        select(&items, &visible, RECOMMENDED);
        assert!(items.iter().all(|r| r.selected));
        select(&items, &visible, CLEAR);
        assert!(items.iter().all(|r| !r.selected));
    }
    #[test]
    fn search_matches_path_and_bilingual_fonts() {
        let mut row = Choice {
            key: "C:/Apps/Editor.exe".into(),
            language: 1,
            ..Default::default()
        };
        assert!(matches(&row, 1, "editor"));
        assert!(!matches(&row, 2, "editor"));
        row.language = 0;
        assert!(matches(&row, 2, "editor"));
        assert!(!matches(&row, 2, "missing"));
    }
}
