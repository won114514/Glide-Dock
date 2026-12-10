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
    ReleaseRouteMode, SettingsAccountView, SettingsDiagnosticsView, SettingsFeedbackView,
    SettingsFontManageView, SettingsUpdateView, SettingsValues, StartupChoice,
};
use dock_platform_windows::fonts::load_font_catalog;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel, SharedPixelBuffer};

use crate::auth_window::apply_auth_window_view;
use crate::fonts::{
    FontCatalogLists, FontManager, apply_font_catalog_to_font_manager,
    apply_font_manage_view_to_font_manager, apply_font_pickers_to_settings_window,
    apply_settings_font_family,
};
use crate::settings_window::{
    apply_account_view, apply_diagnostics_view, apply_feedback_view, apply_update_view,
    populate_values,
};
use crate::update_window::apply_update_window_view;
use crate::{AuthWindow, FontManagerWindow, SettingsWindow, UpdateWindow};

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
    let font_manager = FontManager::new(font_catalog.clone());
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
    apply_diagnostics_view(&window, &preview_diagnostics_view());
    apply_account_view(&window, &preview_account_view());
    apply_feedback_view(&window, &preview_feedback_view());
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
            page: 5,
            subpage: "",
            theme: "dark",
            system_dark: true,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "36-settings-account-light.png",
            page: 4,
            subpage: "",
            theme: "light",
            system_dark: false,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "33-settings-about-light.png",
            page: 6,
            subpage: "",
            theme: "light",
            system_dark: false,
            accent: "blue",
        },
        PreviewShotSpec {
            filename: "35-settings-open-source-light.png",
            page: 6,
            subpage: "open-source",
            theme: "light",
            system_dark: false,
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

    // Render standalone AuthWindow previews (`38-auth-idle-light.png`, `39-auth-waiting-light.png`, `40-auth-success-dark.png`).
    let mut auth_idle_view = preview_account_view();
    auth_idle_view.logged_in = false;
    auth_idle_view.authorizing = false;
    render_auth_preview(
        directory,
        "38-auth-idle-light.png",
        &elapsed_ms,
        &resolved_fonts.primary_family,
        "light",
        &auth_idle_view,
        false,
    )?;
    let mut auth_waiting_view = preview_account_view();
    auth_waiting_view.logged_in = false;
    auth_waiting_view.authorizing = true;
    render_auth_preview(
        directory,
        "39-auth-waiting-light.png",
        &elapsed_ms,
        &resolved_fonts.primary_family,
        "light",
        &auth_waiting_view,
        false,
    )?;
    render_auth_preview(
        directory,
        "40-auth-success-dark.png",
        &elapsed_ms,
        &resolved_fonts.primary_family,
        "dark",
        &preview_account_view(),
        true,
    )?;

    Ok(())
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

fn render_auth_preview(
    directory: &Path,
    filename: &str,
    elapsed_ms: &Arc<AtomicU64>,
    font_family: &str,
    theme: &str,
    view: &SettingsAccountView,
    just_logged_in: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let aw = AuthWindow::new()?;
    let msw = LAST_PREVIEW_ADAPTER
        .with(|slot| slot.borrow().clone())
        .ok_or("missing AuthWindow software adapter")?;
    let w = (448.0 * PREVIEW_SCALE_FACTOR).round() as u32;
    let h = (420.0 * PREVIEW_SCALE_FACTOR).round() as u32;
    msw.window()
        .dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: PREVIEW_SCALE_FACTOR,
        });
    msw.set_size(PhysicalSize::new(w, h));
    aw.set_theme(theme.into());
    aw.set_accent("blue".into());
    aw.set_system_dark(theme == "dark");
    aw.set_font_family(font_family.into());
    apply_auth_window_view(&aw, view, just_logged_in);
    aw.show()?;
    for _ in 0..35 {
        elapsed_ms.fetch_add(16, Ordering::Relaxed);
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
        hwid_short: "A3F9-8C21-D4E0".to_string(),
        device_model: "Lenovo ThinkBook 16+ G6 AHP".to_string(),
        os_version: "Windows 11 24H2 (Build 26100.2605)".to_string(),
        cpu_memory: "AMD Ryzen 7 8845H（16 核心 / 32.0 GB）".to_string(),
        gpu_name: "AMD Radeon 780M Graphics（2048 MB 显存）".to_string(),
        displays: "主屏 2560×1600 @120Hz (150%)".to_string(),
        renderer_mode: "Direct2D GPU 硬件加速".to_string(),
    }
}

fn preview_account_view() -> SettingsAccountView {
    SettingsAccountView {
        logged_in: true,
        authorizing: false,
        user_name: "won".into(),
        user_email: "won@example.com".into(),
        user_role: "user".into(),
        hwid_short: "A3F9-8C21-D4E0".into(),
        device_model: "Lenovo ThinkBook 16+ G6 AHP".into(),
        os_version: "Windows 11 24H2 (Build 26100.2605)".into(),
        gpu_name: "AMD Radeon 780M Graphics".into(),
        status: "已授权登录：won".into(),
        error: String::new(),
        api_origin: "https://dock.xiaowon.cn".into(),
    }
}

fn preview_feedback_view() -> SettingsFeedbackView {
    SettingsFeedbackView {
        submitting: false,
        stage: String::new(),
        recent_logs_summary: "最近 3 次会话日志（约 42.3 KB）".into(),
        last_ticket_code: String::new(),
        last_ticket_url: String::new(),
        error: String::new(),
    }
}

fn preview_update_view() -> SettingsUpdateView {
    let version = env!("CARGO_PKG_VERSION").to_string();
    SettingsUpdateView {
        managed: true,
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
        latest_version: "0.6.0".into(),
        source: "CNB（36 ms）".into(),
        installer_size: 24_800_000,
        release_notes: "【新特性】\n• 全局字体配置统一同步至所有设置与弹窗界面\n• 独立软件更新窗口，支持手动检查后按需下载与断点续传\n\n【修复与优化】\n• 精简关于页结构，减少常驻布局开销".into(),
        status: "发现新版本 v0.6.0，可在更新窗口中下载安装。".into(),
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
        latest_version: "0.6.0".into(),
        source: "CNB（36 ms）".into(),
        installer_size: 24_800_000,
        release_notes: "【新特性】\n• 全局字体配置统一同步至所有设置与弹窗界面\n• 独立软件更新窗口，支持后台静默下载后直接一键安装".into(),
        status: "v0.6.0 已下载并校验完成，确认后即可安装。".into(),
        ..Default::default()
    }
}

/// Encodes packed 24-bit RGB scanlines (`width * height * 3`) into a valid
/// PNG compressed via PNG Sub filtering and RFC 1951 Fixed-Huffman DEFLATE.
fn encode_png_rgb(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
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
