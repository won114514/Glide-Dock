//! Headless Slint software-renderer preview generator (`glide-settings --render-preview`).
//!
//! Renders every page of the live `SettingsWindow` component through Slint's
//! `MinimalSoftwareWindow` so documentation and `README.md` screenshots always
//! match the current UI layout, tokens, and version.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dock_core::fonts::FontCatalogEntry;
use dock_core::settings_ipc::{
    DockItemIconView, IconPackView, ReleaseRouteMode, SettingsDiagnosticsView,
    SettingsFontManageView, SettingsIconManageView, SettingsUpdateView, SettingsValues,
    StartupChoice,
};
use dock_core::{IconOrigin, IconPackSource, ItemKind};
use dock_platform_windows::fonts::load_font_catalog;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Image, PhysicalSize, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

use crate::fonts::{
    FontCatalogLists, FontManager, apply_font_catalog_to_font_manager,
    apply_font_manage_view_to_font_manager, apply_font_pickers_to_settings_window,
    apply_settings_font_family,
};
use crate::icon_manager_window::{
    DOCK_ITEM_LOGICAL_PX, IconPackLists, IconThumbCache, IconThumbLoader, PACK_PREVIEW_LOGICAL_PX,
    PICKER_CELL_LOGICAL_PX, PackPickerState, apply_icon_manager_data,
    apply_icon_picker_to_settings_window, refresh_filtered_dock_items, thumb_size_for_window,
};
use crate::settings_window::{apply_diagnostics_view, apply_update_view, populate_values};
use crate::update_window::apply_update_window_view;
use crate::{FontManagerWindow, IconManagerWindow, SettingsWindow, UpdateWindow};

const PREVIEW_SCALE_FACTOR: f32 = 1.5;
const PREVIEW_LOGICAL_W: f32 = 980.0;
const PREVIEW_LOGICAL_H: f32 = 720.0;

thread_local! {
    static LAST_PREVIEW_ADAPTER: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct PreviewPlatform {
    elapsed_ms: Arc<AtomicU64>,
}

impl Platform for PreviewPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let msw = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        LAST_PREVIEW_ADAPTER.with(|slot| *slot.borrow_mut() = Some(msw.clone()));
        Ok(msw)
    }

    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(self.elapsed_ms.load(Ordering::Relaxed))
    }
}

struct PreviewShotSpec<'a> {
    filename: &'a str,
    page: i32,
    subpage: &'a str,
    theme: &'a str,
    system_dark: bool,
    accent: &'a str,
}

/// Renders all `SettingsWindow` page screenshots and the `FontManagerWindow` popup into `directory`.
pub(crate) fn render_settings_previews(directory: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(directory)?;

    let elapsed_ms = Arc::new(AtomicU64::new(0));
    slint::platform::set_platform(Box::new(PreviewPlatform {
        elapsed_ms: Arc::clone(&elapsed_ms),
    }))
    .map_err(|error| format!("failed to install Slint software platform: {error}"))?;

    let font_catalog = preview_font_catalog();
    let font_lists = FontCatalogLists::from_catalog(&font_catalog);
    let font_manager = FontManager::new(std::sync::Arc::from(font_catalog.as_slice()));
    let resolved_fonts = font_manager.apply_pair("system", "follow_zh");

    let window = SettingsWindow::new()?;
    let msw = LAST_PREVIEW_ADAPTER
        .with(|slot| slot.borrow().clone())
        .ok_or("missing SettingsWindow software adapter")?;
    let phys_w = (PREVIEW_LOGICAL_W * PREVIEW_SCALE_FACTOR).round() as u32;
    let phys_h = (PREVIEW_LOGICAL_H * PREVIEW_SCALE_FACTOR).round() as u32;
    msw.window()
        .dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: PREVIEW_SCALE_FACTOR,
        });
    msw.set_size(PhysicalSize::new(phys_w, phys_h));

    let values = SettingsValues::default();
    window.set_available_width(1920.0);
    window.set_available_height(1080.0);
    window.set_app_version(env!("CARGO_PKG_VERSION").into());
    apply_font_pickers_to_settings_window(&window, &font_catalog, &font_lists);
    populate_values(&window, &values, &font_lists);
    window.set_gpu_acceleration(true);
    window.set_startup_enabled(true);
    window.set_startup_mode(StartupChoice::Task.as_id().into());
    apply_settings_font_family(&window, &resolved_fonts.primary_family, false);
    window.set_error_toast("".into());
    let sample_packs = preview_icon_packs();
    let sample_items = preview_dock_item_icons();
    let sample_pack_lists = IconPackLists::from_packs(&sample_packs);
    apply_icon_picker_to_settings_window(
        &window,
        "minimal-rounded",
        &sample_packs,
        &sample_items,
        &sample_pack_lists,
    );
    apply_diagnostics_view(&window, &preview_diagnostics_view());
    apply_update_view(&window, &preview_update_view());

    window.show()?;

    let shots = [
        PreviewShotSpec {
            filename: "11-settings-light.png",
            page: 0,
            subpage: "",
            theme: "light",
            system_dark: false,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "12-settings-dark.png",
            page: 1,
            subpage: "",
            theme: "dark",
            system_dark: true,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "30-settings-behavior-light.png",
            page: 2,
            subpage: "",
            theme: "light",
            system_dark: false,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "31-settings-motion-dark.png",
            page: 3,
            subpage: "",
            theme: "dark",
            system_dark: true,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "32-settings-diagnostics-dark.png",
            page: 4,
            subpage: "",
            theme: "dark",
            system_dark: true,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "33-settings-about-light.png",
            page: 5,
            subpage: "",
            theme: "light",
            system_dark: false,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "35-settings-open-source-light.png",
            page: 5,
            subpage: "open-source",
            theme: "light",
            system_dark: false,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "41-settings-support-light.png",
            page: 5,
            subpage: "support",
            theme: "light",
            system_dark: false,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "42-settings-support-dark.png",
            page: 5,
            subpage: "support",
            theme: "dark",
            system_dark: true,
            accent: "blue",
        },
    ];

    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(phys_w, phys_h);
    for shot in shots {
        window.set_theme(shot.theme.into());
        window.set_system_dark(shot.system_dark);
        window.set_accent(shot.accent.into());
        window.set_page(shot.page);
        window.set_subpage(shot.subpage.into());

        // Advance Slint timers & animations so page transitions, accent pill
        // glides, and Light/Dark theme crossfades settle to 100%.
        for _ in 0..8 {
            elapsed_ms.fetch_add(120, Ordering::Relaxed);
            slint::platform::update_timers_and_animations();
        }
        msw.window().request_redraw();
        let redrawn = msw.draw_if_needed(|renderer| {
            let stride = buffer.width() as usize;
            renderer.render(buffer.make_mut_slice(), stride);
        });
        if !redrawn {
            return Err(format!("Slint did not render {}", shot.filename).into());
        }
        let png = encode_png_rgb(phys_w, phys_h, buffer.as_bytes());
        std::fs::write(directory.join(shot.filename), png)?;
    }

    // Render standalone FontManagerWindow preview (`34-font-manager-light.png`).
    window.set_theme("light".into());
    window.set_system_dark(false);
    let fm_window = FontManagerWindow::new()?;
    let fm_msw = LAST_PREVIEW_ADAPTER
        .with(|slot| slot.borrow().clone())
        .ok_or("missing FontManagerWindow software adapter")?;
    let fm_w = (740.0 * PREVIEW_SCALE_FACTOR).round() as u32;
    let fm_h = (600.0 * PREVIEW_SCALE_FACTOR).round() as u32;
    fm_msw
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: PREVIEW_SCALE_FACTOR,
        });
    fm_msw.set_size(PhysicalSize::new(fm_w, fm_h));
    fm_window.set_theme("light".into());
    fm_window.set_system_dark(false);
    fm_window.set_font_family(resolved_fonts.primary_family.clone().into());
    apply_font_catalog_to_font_manager(&fm_window, &font_catalog, &HashSet::new());
    apply_font_manage_view_to_font_manager(&fm_window, &preview_font_manage_view(), false);
    fm_window.show()?;
    for _ in 0..4 {
        elapsed_ms.fetch_add(120, Ordering::Relaxed);
        slint::platform::update_timers_and_animations();
    }
    fm_msw.window().request_redraw();
    let mut fm_buffer = SharedPixelBuffer::<Rgb8Pixel>::new(fm_w, fm_h);
    let fm_redrawn = fm_msw.draw_if_needed(|renderer| {
        let stride = fm_buffer.width() as usize;
        renderer.render(fm_buffer.make_mut_slice(), stride);
    });
    if !fm_redrawn {
        return Err("Slint did not render 34-font-manager-light.png".into());
    }
    let fm_png = encode_png_rgb(fm_w, fm_h, fm_buffer.as_bytes());
    std::fs::write(directory.join("34-font-manager-light.png"), fm_png)?;

    // Render standalone UpdateWindow previews (`36-update-available-light.png` & `37-update-ready-dark.png`).
    render_update_preview(
        directory,
        "36-update-available-light.png",
        &elapsed_ms,
        &resolved_fonts.primary_family,
        "light",
        false,
        &preview_available_update_view(),
    )?;
    render_update_preview(
        directory,
        "37-update-ready-dark.png",
        &elapsed_ms,
        &resolved_fonts.primary_family,
        "dark",
        true,
        &preview_ready_update_view(),
    )?;

    // Render IconManagerWindow previews (`43` packs light, `44` items dark, `45` picker light).
    render_icon_manager_previews(
        directory,
        &elapsed_ms,
        &resolved_fonts.primary_family,
        &sample_packs,
        &sample_items,
    )?;

    Ok(())
}

fn synthetic_icon(r: u8, g: u8, b: u8, size: u32) -> Image {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(size, size);
    let edge = size as f32;
    let rad = edge * 0.24;
    let pad = edge * 0.08;
    let ring_r = edge * 0.21;
    let ring_w = (edge * 0.065).max(1.5);
    let slice = buf.make_mut_slice();
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let cx = fx - edge * 0.5;
            let cy = fy - edge * 0.5;
            let dx = cx.abs() - (edge * 0.5 - pad - rad);
            let dy = cy.abs() - (edge * 0.5 - pad - rad);
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - rad;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            let shade = 1.0 - (fy / edge) * 0.22;
            let mut cr = r as f32 * shade;
            let mut cg = g as f32 * shade;
            let mut cb = b as f32 * shade;
            // Crisp white ring emblem inside so edge sharpness is obvious at a glance.
            let ring_dist = (cx.hypot(cy) - ring_r).abs() - ring_w * 0.5;
            let ring_cov = (0.5 - ring_dist).clamp(0.0, 1.0) * 0.92;
            cr = cr * (1.0 - ring_cov) + 255.0 * ring_cov;
            cg = cg * (1.0 - ring_cov) + 255.0 * ring_cov;
            cb = cb * (1.0 - ring_cov) + 255.0 * ring_cov;
            let a = (cov * 255.0).round() as u8;
            let max_rgb = f32::from(a);
            let pr = (cr * cov).round().clamp(0.0, max_rgb) as u8;
            let pg = (cg * cov).round().clamp(0.0, max_rgb) as u8;
            let pb = (cb * cov).round().clamp(0.0, max_rgb) as u8;
            slice[(y * size + x) as usize] = Rgba8Pixel::new(pr, pg, pb, a);
        }
    }
    Image::from_rgba8_premultiplied(buf)
}

fn render_icon_manager_previews(
    directory: &Path,
    elapsed_ms: &Arc<AtomicU64>,
    font_family: &str,
    packs: &[IconPackView],
    items: &[DockItemIconView],
) -> Result<(), Box<dyn std::error::Error>> {
    let im = IconManagerWindow::new()?;
    let msw = LAST_PREVIEW_ADAPTER
        .with(|slot| slot.borrow().clone())
        .ok_or("missing IconManagerWindow software adapter")?;
    let w = (860.0 * PREVIEW_SCALE_FACTOR).round() as u32;
    let h = (650.0 * PREVIEW_SCALE_FACTOR).round() as u32;
    msw.window()
        .dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: PREVIEW_SCALE_FACTOR,
        });
    msw.set_size(PhysicalSize::new(w, h));
    im.set_font_family(font_family.into());

    let pack_px = thumb_size_for_window(&im, PACK_PREVIEW_LOGICAL_PX);
    let item_px = thumb_size_for_window(&im, DOCK_ITEM_LOGICAL_PX);
    let picker_px = thumb_size_for_window(&im, PICKER_CELL_LOGICAL_PX);
    let mut cache = IconThumbCache::default();
    let colors: [(u8, u8, u8); 6] = [
        (59, 130, 246),
        (16, 185, 129),
        (139, 92, 246),
        (249, 115, 22),
        (236, 72, 153),
        (14, 165, 233),
    ];
    for (i, pack) in packs.iter().enumerate() {
        for (slot, p) in pack.preview_paths.iter().enumerate() {
            let (r, g, b) = colors[(i * 2 + slot) % colors.len()];
            cache.insert(p.clone(), pack_px, synthetic_icon(r, g, b, pack_px));
        }
    }
    for (i, item) in items.iter().enumerate() {
        if !item.resolved_icon_path.is_empty() {
            let (r, g, b) = colors[i % colors.len()];
            cache.insert(
                item.resolved_icon_path.clone(),
                item_px,
                synthetic_icon(r, g, b, item_px),
            );
        }
    }
    let loader = IconThumbLoader::default();
    let manage = SettingsIconManageView {
        busy: false,
        status: String::new(),
        error: String::new(),
        active_pack_id: "minimal-rounded".into(),
        icons_dir: String::new(),
    };
    apply_icon_manager_data(&im, packs, items, &manage, &cache, &loader);
    im.show()?;

    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(w, h);
    let draw = |name: &str,
                buf: &mut SharedPixelBuffer<Rgb8Pixel>|
     -> Result<(), Box<dyn std::error::Error>> {
        for _ in 0..6 {
            elapsed_ms.fetch_add(120, Ordering::Relaxed);
            slint::platform::update_timers_and_animations();
        }
        msw.window().request_redraw();
        let redrawn = msw.draw_if_needed(|renderer| {
            let stride = buf.width() as usize;
            renderer.render(buf.make_mut_slice(), stride);
        });
        if !redrawn {
            return Err(format!("Slint did not render {name}").into());
        }
        std::fs::write(directory.join(name), encode_png_rgb(w, h, buf.as_bytes()))?;
        Ok(())
    };

    // 43: Tab 0 (Icon Packs) - Light
    im.set_theme("light".into());
    im.set_system_dark(false);
    im.set_active_tab(0);
    im.set_picker_open(false);
    draw("43-icon-manager-packs-light.png", &mut buffer)?;

    // 44: Tab 1 (Dock Items) - Dark
    im.set_theme("dark".into());
    im.set_system_dark(true);
    im.set_active_tab(1);
    im.set_item_filter(0);
    im.set_item_query("".into());
    refresh_filtered_dock_items(&im, items, 0, "", &cache, &loader);
    draw("44-icon-manager-items-dark.png", &mut buffer)?;

    // 45: Pack Picker Modal (5-column grid) - Light
    im.set_theme("light".into());
    im.set_system_dark(false);
    let sample_entries: Vec<(String, std::path::PathBuf)> = [
        "apps/vscode.png",
        "apps/chrome.png",
        "apps/msedge.png",
        "apps/wechat.png",
        "apps/telegram.png",
        "apps/steam.png",
        "apps/spotify.png",
        "apps/obsidian.png",
        "apps/figma.png",
        "apps/notion.png",
        "system/start_menu.png",
        "system/recycle_bin_empty.png",
        "system/this_pc.png",
        "generic/folder.png",
        "generic/file.png",
    ]
    .into_iter()
    .enumerate()
    .map(|(i, rel)| {
        let (r, g, b) = colors[i % colors.len()];
        let abs = std::path::PathBuf::from(format!("preview-icon://{rel}"));
        cache.insert(
            abs.to_string_lossy().into_owned(),
            picker_px,
            synthetic_icon(r, g, b, picker_px),
        );
        (rel.to_string(), abs)
    })
    .collect();
    let picker = Arc::new(std::sync::Mutex::new(PackPickerState {
        target_item_id: 4,
        target_name: "OBS Studio".into(),
        pack_id: "minimal-rounded".into(),
        all_entries: sample_entries,
        query: String::new(),
        limit: 80,
    }));
    im.set_picker_target_name("OBS Studio".into());
    im.set_picker_query("".into());
    crate::icon_manager_window::refresh_picker_rows(&im, &picker, &cache, &loader);
    im.set_picker_open(true);
    draw("45-icon-manager-picker-light.png", &mut buffer)?;

    Ok(())
}

fn preview_icon_packs() -> Vec<IconPackView> {
    vec![
        IconPackView {
            id: "minimal-rounded".into(),
            name: "Minimal Rounded 极简圆角".into(),
            author: "Glide Studio".into(),
            description: "统一 256×256 正视圆角矩形与柔和光影，适配浅色与深色主题。".into(),
            license: "CC-BY-4.0".into(),
            source: IconPackSource::Local,
            icon_count: 186,
            matched_count: 4,
            total_matchable: 6,
            active: true,
            preview_paths: (0..4)
                .map(|i| format!("preview-pack://minimal/{i}"))
                .collect(),
        },
        IconPackView {
            id: "fluent-mono".into(),
            name: "Fluent Mono 单色线稿".into(),
            author: "Community".into(),
            description: "极简低饱和图标风格，适合清透玻璃与液态玻璃材质。".into(),
            license: "MIT".into(),
            source: IconPackSource::Local,
            icon_count: 94,
            matched_count: 3,
            total_matchable: 6,
            active: false,
            preview_paths: (0..4).map(|i| format!("preview-pack://mono/{i}")).collect(),
        },
    ]
}

fn preview_dock_item_icons() -> Vec<DockItemIconView> {
    vec![
        DockItemIconView {
            id: 1,
            display_name: "开始菜单".into(),
            target_summary: "系统小组件".into(),
            kind: ItemKind::Widget,
            custom_icon: None,
            origin: IconOrigin::Default,
            resolved_icon_path: String::new(),
            unmatched: true,
        },
        DockItemIconView {
            id: 2,
            display_name: "Visual Studio Code".into(),
            target_summary: "Code.exe".into(),
            kind: ItemKind::Application,
            custom_icon: None,
            origin: IconOrigin::PackAuto,
            resolved_icon_path: "preview-item://code".into(),
            unmatched: false,
        },
        DockItemIconView {
            id: 3,
            display_name: "Microsoft Edge".into(),
            target_summary: "msedge.exe".into(),
            kind: ItemKind::Application,
            custom_icon: None,
            origin: IconOrigin::PackAuto,
            resolved_icon_path: "preview-item://edge".into(),
            unmatched: false,
        },
        DockItemIconView {
            id: 4,
            display_name: "OBS Studio".into(),
            target_summary: "obs64.exe".into(),
            kind: ItemKind::Application,
            custom_icon: None,
            origin: IconOrigin::Default,
            resolved_icon_path: "preview-item://obs".into(),
            unmatched: true,
        },
        DockItemIconView {
            id: 5,
            display_name: "网易云音乐".into(),
            target_summary: "cloudmusic.exe".into(),
            kind: ItemKind::Application,
            custom_icon: Some("custom/0123456789abcdef.png".into()),
            origin: IconOrigin::CustomFile,
            resolved_icon_path: "preview-item://music".into(),
            unmatched: false,
        },
        DockItemIconView {
            id: 6,
            display_name: "下载".into(),
            target_summary: "文件夹".into(),
            kind: ItemKind::Folder,
            custom_icon: Some("pack/minimal-rounded/generic/folder.png".into()),
            origin: IconOrigin::PackManual,
            resolved_icon_path: "preview-item://folder".into(),
            unmatched: false,
        },
    ]
}

fn render_update_preview(
    directory: &Path,
    filename: &str,
    elapsed_ms: &Arc<AtomicU64>,
    font_family: &str,
    theme: &str,
    system_dark: bool,
    view: &SettingsUpdateView,
) -> Result<(), Box<dyn std::error::Error>> {
    let uw = UpdateWindow::new()?;
    let msw = LAST_PREVIEW_ADAPTER
        .with(|slot| slot.borrow().clone())
        .ok_or("missing UpdateWindow software adapter")?;
    let w = (580.0 * PREVIEW_SCALE_FACTOR).round() as u32;
    let h = (460.0 * PREVIEW_SCALE_FACTOR).round() as u32;
    msw.window()
        .dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: PREVIEW_SCALE_FACTOR,
        });
    msw.set_size(PhysicalSize::new(w, h));
    uw.set_theme(theme.into());
    uw.set_accent("blue".into());
    uw.set_system_dark(system_dark);
    uw.set_font_family(font_family.into());
    apply_update_window_view(&uw, view);
    uw.show()?;
    for _ in 0..4 {
        elapsed_ms.fetch_add(120, Ordering::Relaxed);
        slint::platform::update_timers_and_animations();
    }
    msw.window().request_redraw();
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(w, h);
    let redrawn = msw.draw_if_needed(|renderer| {
        let stride = buffer.width() as usize;
        renderer.render(buffer.make_mut_slice(), stride);
    });
    if !redrawn {
        return Err(format!("Slint did not render {filename}").into());
    }
    let png = encode_png_rgb(w, h, buffer.as_bytes());
    std::fs::write(directory.join(filename), png)?;
    Ok(())
}

fn preview_font_catalog() -> Vec<FontCatalogEntry> {
    let mut catalog = load_font_catalog();
    if catalog.is_empty() {
        catalog = vec![
            FontCatalogEntry {
                id: "noto-sans-sc".into(),
                name: "思源黑体 (Noto Sans SC)".into(),
                family: "Noto Sans SC".into(),
                language: dock_core::FontLanguage::Zh,
                dir: "NotoSansSC".into(),
                files: vec!["NotoSansSC-VF.ttf".into()],
                license: "SIL OFL 1.1".into(),
                bundled: true,
                archive: "Glide-Dock-font-noto-sans-sc.zip".into(),
                archive_bytes: 8_400_000,
                sha256: String::new(),
                total_bytes: 16_800_000,
                installed: true,
                local: false,
            },
            FontCatalogEntry {
                id: "smiley-sans".into(),
                name: "得意黑 (Smiley Sans)".into(),
                family: "Smiley Sans".into(),
                language: dock_core::FontLanguage::Zh,
                dir: "SmileySans".into(),
                files: vec!["SmileySans-Oblique.ttf".into()],
                license: "SIL OFL 1.1".into(),
                bundled: true,
                archive: "Glide-Dock-font-smiley-sans.zip".into(),
                archive_bytes: 1_632_000,
                sha256: String::new(),
                total_bytes: 0,
                installed: false,
                local: false,
            },
            FontCatalogEntry {
                id: "open-runde".into(),
                name: "Open Runde".into(),
                family: "Open Runde".into(),
                language: dock_core::FontLanguage::En,
                dir: "OpenRunde".into(),
                files: vec!["OpenRunde-Regular.otf".into()],
                license: "SIL OFL 1.1".into(),
                bundled: true,
                archive: "Glide-Dock-font-open-runde.zip".into(),
                archive_bytes: 1_180_000,
                sha256: String::new(),
                total_bytes: 0,
                installed: false,
                local: false,
            },
        ];
    } else {
        for entry in &mut catalog {
            if matches!(entry.id.as_str(), "noto-sans-sc" | "open-runde") {
                entry.installed = true;
            }
        }
    }
    catalog
}

fn preview_font_manage_view() -> SettingsFontManageView {
    SettingsFontManageView {
        busy: false,
        active_id: String::new(),
        progress: 0,
        status: "支持从云端仓库按需批量下载并即时应用，卸载后自动恢复默认系统字体。".to_string(),
        requires_uac: false,
        can_cancel: false,
        catalog_loading: false,
        catalog_tag: "v1.0.0".into(),
        catalog_source: "CNB（28 ms）".into(),
        catalog_error: String::new(),
        error: String::new(),
    }
}

fn preview_diagnostics_view() -> SettingsDiagnosticsView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsDiagnosticsView {
        version: version.clone(),
        pid: "18420".to_string(),
        memory: "14.8 MiB 专用工作集".to_string(),
        privilege: "标准用户权限（Medium 完整性）".to_string(),
        uac: "已启用（需要时按需提权）".to_string(),
        guard: "运行中（--guard 自动守护）".to_string(),
        explorer_pid: "9240".to_string(),
        startup: "已启用（计划任务 · 无需管理员权限）".to_string(),
        dock_zh_font: "系统默认（微软雅黑）".to_string(),
        dock_en_font: "跟随中文字体（Segoe UI）".to_string(),
        compatibility: "正常（无兼容模式覆盖）".to_string(),
        shortcut: "开始菜单快捷方式就绪".to_string(),
        exe_path: "C:\\Program Files\\Glide-Dock\\glide-dock.exe".to_string(),
        config_path: "%APPDATA%\\Glide-Dock\\config.json".to_string(),
        log_dir: "%LOCALAPPDATA%\\Glide-Dock\\logs".to_string(),
        report: format!("Glide-Dock v{version} diagnostics OK"),
        device_model: "Lenovo ThinkBook 16+ G6 AHP".to_string(),
        os_version: "Windows 11 24H2 (Build 26100.2605)".to_string(),
        cpu_memory: "AMD Ryzen 7 8845H（16 核心 / 32.0 GB）".to_string(),
        gpu_name: "AMD Radeon 780M Graphics（2048 MB 显存）".to_string(),
        displays: "主屏 2560×1600 @120Hz (150%)".to_string(),
        renderer_mode: "Direct2D GPU 硬件加速".to_string(),
    }
}

fn preview_update_view() -> SettingsUpdateView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsUpdateView {
        managed: true,
        store: false,
        checking: false,
        downloading: false,
        ready: false,
        launching: false,
        progress: 0,
        current_version: version,
        latest_version: String::new(),
        source: "CNB 国内源".to_string(),
        status: "当前已是最新版本，双源连接正常。".to_string(),
        cnb_status: "可用（42 ms · CNB 国内镜像）".to_string(),
        github_status: "可用（168 ms · GitHub Releases）".to_string(),
        last_check_text: "刚刚检查 · 无可用更新".to_string(),
        release_notes: String::new(),
        check_on_startup: true,
        check_interval_hours: 6,
        notify_popup: true,
        route_mode: ReleaseRouteMode::Smart,
        installer_size: 0,
        can_cancel: false,
        has_partial: false,
        error: String::new(),
    }
}

fn preview_available_update_view() -> SettingsUpdateView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsUpdateView {
        managed: true,
        current_version: version,
        latest_version: "0.6.2".into(),
        source: "CNB（36 ms）".into(),
        installer_size: 24_800_000,
        release_notes: "【新特性】\n• 全局字体配置统一同步至所有设置与弹窗界面\n• 独立软件更新窗口，支持手动检查后按需下载与断点续传\n\n【修复与优化】\n• 精简关于页结构，减少常驻布局开销".into(),
        status: "发现新版本 v0.6.2，可在更新窗口中下载安装。".into(),
        ..Default::default()
    }
}

fn preview_ready_update_view() -> SettingsUpdateView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsUpdateView {
        managed: true,
        ready: true,
        progress: 100,
        current_version: version,
        latest_version: "0.6.2".into(),
        source: "CNB（36 ms）".into(),
        installer_size: 24_800_000,
        release_notes: "【新特性】\n• 全局字体配置统一同步至所有设置与弹窗界面\n• 独立软件更新窗口，支持后台静默下载后直接一键安装".into(),
        status: "v0.6.2 已下载并校验完成，确认后即可安装。".into(),
        ..Default::default()
    }
}

/// Encodes packed 24-bit RGB scanlines (`width * height * 3`) into a valid
/// PNG compressed via PNG Sub filtering and RFC 1951 Fixed-Huffman DEFLATE.
pub(crate) fn encode_png_rgb(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let row_bytes = (width as usize) * 3;
    let mut filtered = Vec::with_capacity((row_bytes + 1) * (height as usize));
    for y in 0..(height as usize) {
        let row = &rgb[y * row_bytes..(y + 1) * row_bytes];
        filtered.push(1); // PNG Sub filter
        for x in 0..row_bytes {
            let left = if x >= 3 { row[x - 3] } else { 0 };
            filtered.push(row[x].wrapping_sub(left));
        }
    }

    let compressed = zlib_deflate_fixed(&filtered);

    let mut out = Vec::with_capacity(compressed.len() + 64);
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // color type RGB
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    push_png_chunk(&mut out, b"IDAT", &compressed);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let crc = crc32_png(kind, payload);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_png(kind: &[u8; 4], payload: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in kind.iter().chain(payload.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for chunk in data.chunks(5_552) {
        for &byte in chunk {
            s1 += u32::from(byte);
            s2 += s1;
        }
        s1 %= MOD_ADLER;
        s2 %= MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn zlib_deflate_fixed(data: &[u8]) -> Vec<u8> {
    let mut writer = DeflateBitWriter::new(data.len() / 2 + 32);
    // Zlib header: CM=8 (deflate), CINFO=7 (32K window), FLEVEL=1, FCHECK
    writer.out.push(0x78);
    writer.out.push(0x5E);
    // BFINAL = 1, BTYPE = 01 (Fixed Huffman)
    writer.write_bits(1, 1);
    writer.write_bits(1, 2);

    const HASH_BITS: usize = 14;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    let mut head = vec![u32::MAX; HASH_SIZE];
    let mut prev = vec![u32::MAX; data.len()];

    let mut pos = 0usize;
    while pos < data.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        if pos + 3 <= data.len() {
            let hash = hash3(&data[pos..]) & (HASH_SIZE - 1);
            let mut candidate = head[hash];
            head[hash] = pos as u32;
            let min_pos = pos.saturating_sub(32_768);
            let max_match = (data.len() - pos).min(258);
            let mut steps = 0usize;
            while candidate != u32::MAX && (candidate as usize) >= min_pos && steps < 16 {
                let cand_idx = candidate as usize;
                if data[cand_idx] == data[pos]
                    && data[cand_idx + 1] == data[pos + 1]
                    && data[cand_idx + 2] == data[pos + 2]
                {
                    let mut len = 3usize;
                    while len < max_match && data[cand_idx + len] == data[pos + len] {
                        len += 1;
                    }
                    if len > best_len {
                        best_len = len;
                        best_dist = pos - cand_idx;
                        if len >= 64 {
                            break;
                        }
                    }
                }
                prev[pos] = candidate;
                candidate = prev[cand_idx];
                steps += 1;
            }
            if best_len < 3 {
                prev[pos] = candidate;
            }
        }

        if best_len >= 3 {
            writer.write_match(best_len, best_dist);
            let end = pos + best_len;
            pos += 1;
            while pos < end {
                if pos + 3 <= data.len() {
                    let hash = hash3(&data[pos..]) & (HASH_SIZE - 1);
                    prev[pos] = head[hash];
                    head[hash] = pos as u32;
                }
                pos += 1;
            }
        } else {
            writer.write_fixed_lit(u16::from(data[pos]));
            pos += 1;
        }
    }

    writer.write_fixed_lit(256); // End of block
    writer.flush();
    let checksum = adler32(data);
    writer.out.extend_from_slice(&checksum.to_be_bytes());
    writer.out
}

#[inline]
fn hash3(slice: &[u8]) -> usize {
    ((usize::from(slice[0]) << 10) ^ (usize::from(slice[1]) << 5) ^ usize::from(slice[2]))
        .wrapping_mul(0x9E37_79B1)
        >> 16
}

struct DeflateBitWriter {
    out: Vec<u8>,
    bit_buf: u64,
    bit_count: u8,
}

impl DeflateBitWriter {
    fn new(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, bits: u32, count: u8) {
        self.bit_buf |= u64::from(bits) << self.bit_count;
        self.bit_count += count;
        while self.bit_count >= 8 {
            self.out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
    }

    #[inline]
    fn write_huffman(&mut self, code_msb: u16, bits: u8) {
        let rev = (u32::from(code_msb.reverse_bits())) >> (16 - bits);
        self.write_bits(rev, bits);
    }

    #[inline]
    fn write_fixed_lit(&mut self, sym: u16) {
        match sym {
            0..=143 => self.write_huffman(0x0030 + sym, 8),
            144..=255 => self.write_huffman(0x0190 + (sym - 144), 9),
            256..=279 => self.write_huffman(sym - 256, 7),
            _ => self.write_huffman(0x00C0 + (sym - 280), 8),
        }
    }

    fn write_match(&mut self, len: usize, dist: usize) {
        const LEN_BASE: [u16; 29] = [
            3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99,
            115, 131, 163, 195, 227, 258,
        ];
        const LEN_EXTRA: [u8; 29] = [
            0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
        ];
        const DIST_BASE: [u16; 30] = [
            1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025,
            1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
        ];
        const DIST_EXTRA: [u8; 30] = [
            0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12,
            12, 13, 13,
        ];

        let l = len as u16;
        let len_idx = match LEN_BASE.binary_search(&l) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        self.write_fixed_lit(257 + len_idx as u16);
        let le = LEN_EXTRA[len_idx];
        if le > 0 {
            self.write_bits(u32::from(l - LEN_BASE[len_idx]), le);
        }

        let d = dist as u16;
        let dist_idx = match DIST_BASE.binary_search(&d) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        self.write_huffman(dist_idx as u16, 5);
        let de = DIST_EXTRA[dist_idx];
        if de > 0 {
            self.write_bits(u32::from(d - DIST_BASE[dist_idx]), de);
        }
    }

    fn flush(&mut self) {
        if self.bit_count > 0 {
            self.out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf = 0;
            self.bit_count = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_png_chunks_and_signature() {
        let mut rgb = Vec::with_capacity(64 * 32 * 3);
        for y in 0..32u8 {
            for x in 0..64u8 {
                rgb.push(x.wrapping_mul(4));
                rgb.push(y.wrapping_mul(8));
                rgb.push(180);
            }
        }
        let png = encode_png_rgb(64, 32, &rgb);
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        assert!(png.len() < rgb.len());
    }
}
