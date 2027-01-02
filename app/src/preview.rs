//! Render the real Dock against generated test backgrounds. No wallpaper
//! files or captured frames are passed to the runtime renderer.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dock_core::layout::{DockGeometry, FrameLayout, Metrics};
use dock_core::models::{BackgroundStyle, DockConfig, DockItem, ItemKind, LaunchType};
use dock_core::state::{DockState, MenuAction, MenuEntry, MenuIcon};
use dock_core::{
    HoverPreset, LaunchPreset, MotionEngine, MotionSnapshot, MotionTuning, Palette, Point,
    ResolvedTheme,
};
use dock_platform_windows::{
    IconImage, LivePreviewStage, ShortcutCandidate, StageArrangeSpec, StageGlassSpec,
    StageMenuOverlay, StoreApp, enumerate_shortcut_candidates, expand_environment, extract_icon,
    resolve, scan_store_apps,
};
use dock_render::icons::IconMap;
use dock_render::preview::{
    FrostedDockPlacement, ShowcaseIcon, build_showcase_icons, compose_fallback_dock_over,
    compose_frosted_dock_over, crop_pixmap, draw_stage_badge, placement_for_dock_base,
    render_showcase_icon, wallpaper as test_background,
};
use dock_render::{
    DockFrame, DockScene, DragVisual, MenuFrame, MenuScene, Renderer, StartMenuStyle,
};
use tiny_skia::{IntSize, Pixmap};

use crate::presenter::{DockPresenter, Submission};
use crate::text::NativeText;

const PREVIEW_SCALE: f32 = 2.0;
const DESKTOP_WIDTH: u32 = 1600;
const DESKTOP_HEIGHT: u32 = 720;
const DESKTOP_BOTTOM_MARGIN: u32 = 64;
const MOTION_WIDTH: u32 = 1600;
const MOTION_HEIGHT: u32 = 460;
const MOTION_BOTTOM_MARGIN: u32 = 54;

/// Selects which icon set `--render-preview` renders onto the dock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PreviewIconMode {
    /// Discover modern installed apps/shortcuts/Store apps first and fall back
    /// per-slot to built-in freeform vector icons when missing (default).
    #[default]
    Auto,
    /// Built-in 256px modern vector showcase icons only.
    Showcase,
    /// Host machine executables extracted via Windows Shell from `demo_config()`.
    System,
}

/// Curated legacy/inbox host applications for `--demo` and `--preview-icons system`.
const SAMPLE_APPS: &[(&str, &[&str])] = &[
    ("文件资源管理器", &["C:\\Windows\\explorer.exe"]),
    (
        "Microsoft Edge",
        &[
            "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
            "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
        ],
    ),
    (
        "终端",
        &[
            "%LOCALAPPDATA%\\Microsoft\\WindowsApps\\wt.exe",
            "C:\\Windows\\System32\\cmd.exe",
        ],
    ),
    (
        "PowerShell",
        &["C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"],
    ),
    ("计算器", &["C:\\Windows\\System32\\calc.exe"]),
    ("记事本", &["C:\\Windows\\System32\\notepad.exe"]),
    ("任务管理器", &["C:\\Windows\\System32\\Taskmgr.exe"]),
    (
        "设置",
        &[
            "C:\\Windows\\ImmersiveControlPanel\\SystemSettings.exe",
            "C:\\Windows\\System32\\control.exe",
        ],
    ),
];

/// Builds the pure vector showcase configuration used when `--preview-icons showcase`
/// is requested or when offline tests inspect the static layout.
#[must_use]
pub fn preview_config() -> (DockConfig, Vec<(u32, ShowcaseIcon)>) {
    let mut config = DockConfig::default();

    let start_id = config.allocate_id();
    config
        .items
        .push(DockItem::widget(start_id, "开始菜单", "start_menu"));

    let sep_left = config.allocate_id();
    config.items.push(DockItem::separator(sep_left));

    let apps: &[(&str, &str, ShowcaseIcon)] = &[
        ("文件", "C:\\Showcase\\files.exe", ShowcaseIcon::Files),
        ("浏览器", "C:\\Showcase\\browser.exe", ShowcaseIcon::Browser),
        ("终端", "C:\\Showcase\\terminal.exe", ShowcaseIcon::Terminal),
        ("代码编辑器", "C:\\Showcase\\code.exe", ShowcaseIcon::Code),
        ("笔记", "C:\\Showcase\\notes.exe", ShowcaseIcon::Notes),
        ("音乐", "C:\\Showcase\\music.exe", ShowcaseIcon::Music),
        ("相册", "C:\\Showcase\\photos.exe", ShowcaseIcon::Photos),
    ];

    let mut icon_pairs = Vec::with_capacity(apps.len() + 1);
    for &(name, path, kind) in apps {
        let id = config.allocate_id();
        config.items.push(DockItem::application(id, name, path));
        icon_pairs.push((id, kind));
    }

    let sep_right = config.allocate_id();
    config.items.push(DockItem::separator(sep_right));

    let settings_id = config.allocate_id();
    config.items.push(DockItem::application(
        settings_id,
        "设置",
        "C:\\Showcase\\settings.exe",
    ));
    icon_pairs.push((settings_id, ShowcaseIcon::Settings));

    (config, icon_pairs)
}

/// Builds the sample configuration used by `--demo` and `--preview-icons system`.
#[must_use]
pub fn demo_config() -> DockConfig {
    let mut config = DockConfig::default();
    let start_id = config.allocate_id();
    config
        .items
        .push(DockItem::widget(start_id, "开始菜单", "start_menu"));
    let sep_id = config.allocate_id();
    config.items.push(DockItem::separator(sep_id));

    for (name, candidates) in SAMPLE_APPS {
        let path = candidates
            .iter()
            .map(|candidate| expand_environment(candidate))
            .find(|candidate| Path::new(candidate).exists())
            .unwrap_or_else(|| expand_environment(candidates[0]));
        let resolved = resolve(&path);
        let mut item = resolved.into_item(0);
        item.display_name = (*name).to_string();
        item.id = config.allocate_id();
        config.items.push(item);
    }
    config
}

/// Renders the full preview gallery into `directory` using `mode`.
pub fn render_previews_with_mode(
    directory: &Path,
    mode: PreviewIconMode,
) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(directory)?;
    let (config, icons) = match mode {
        PreviewIconMode::Auto => build_auto_modern_dock(),
        PreviewIconMode::Showcase => {
            let (cfg, pairs) = preview_config();
            let map = build_showcase_icons(&pairs, 256);
            (cfg, map)
        }
        PreviewIconMode::System => {
            let cfg = demo_config();
            let map = load_system_icons(&cfg);
            (cfg, map)
        }
    };

    let mut renderer = Renderer::with_text_backend(Arc::new(NativeText::system()));
    renderer.set_start_style(StartMenuStyle::Windows11);
    let mut host = PreviewStageHost::new()?;

    let dark = ResolvedTheme::Dark;
    let light = ResolvedTheme::Light;
    let running = running_ids(&config);
    let hover_index = primary_hover_index(&config);
    let menu_index = secondary_hover_index(&config);
    let drag_index = hover_index;
    let drag_target = logical_drag_target(&config, drag_index);

    for (precise, file) in [
        (false, "49-dock-liquid-diffusion.png"),
        (true, "50-dock-liquid-live.png"),
    ] {
        let frame = live_sample(&mut host, &mut renderer, &config, &icons, precise, false)
            .ok_or("live preview requires an unobstructed Windows composition session")?;
        frame.save_png(directory.join(file))?;
    }

    // 1. Dark frosted-glass dock with hover magnification and running dots.
    let (dark_desktop, _) = host.render_desktop_scene(
        &mut renderer,
        &config,
        &icons,
        dark,
        DESKTOP_WIDTH,
        DESKTOP_HEIGHT,
        DESKTOP_BOTTOM_MARGIN,
        DockSample {
            hover_index: Some(hover_index),
            cursor_offset: Point::default(),
            tooltip: false,
            drag: None,
            running: &running,
            unresolved: None,
            error: None,
            motion: MotionSample::SettledHover,
        },
        None,
    )?;
    dark_desktop.save_png(directory.join("01-dock-dark.png"))?;

    // 2. Light theme over the generated light background.
    let (light_desktop, _) = host.render_desktop_scene(
        &mut renderer,
        &config,
        &icons,
        light,
        DESKTOP_WIDTH,
        DESKTOP_HEIGHT,
        DESKTOP_BOTTOM_MARGIN,
        DockSample {
            hover_index: Some(hover_index),
            cursor_offset: Point::default(),
            tooltip: false,
            drag: None,
            running: &running,
            unresolved: None,
            error: None,
            motion: MotionSample::SettledHover,
        },
        None,
    )?;
    light_desktop.save_png(directory.join("02-dock-light.png"))?;

    // 3. First-launch empty dock state.
    let empty = DockConfig::default();
    let (empty_desktop, _) = host.render_desktop_scene(
        &mut renderer,
        &empty,
        &IconMap::new(),
        dark,
        DESKTOP_WIDTH,
        DESKTOP_HEIGHT,
        DESKTOP_BOTTOM_MARGIN,
        DockSample::resting(&[]),
        None,
    )?;
    empty_desktop.save_png(directory.join("03-dock-empty.png"))?;

    // 4. Hover tooltip + 8. High-DPI close-up crop.
    let (tooltip_desktop, tooltip_place) = host.render_desktop_scene(
        &mut renderer,
        &config,
        &icons,
        dark,
        DESKTOP_WIDTH,
        DESKTOP_HEIGHT,
        DESKTOP_BOTTOM_MARGIN,
        DockSample {
            hover_index: Some(menu_index),
            cursor_offset: Point::default(),
            tooltip: true,
            drag: None,
            running: &running,
            unresolved: None,
            error: None,
            motion: MotionSample::SettledHover,
        },
        None,
    )?;
    tooltip_desktop.save_png(directory.join("04-dock-tooltip.png"))?;
    if let Some(closeup) = crop_around_dock(&tooltip_desktop, &tooltip_place, 1280, 390, 140) {
        closeup.save_png(directory.join("08-tooltip-closeup.png"))?;
    }

    // 5. Item context menu + 6. Primary 2.0x HiDPI menu close-up.
    let (menu_desktop, menu_place) = host.render_desktop_scene(
        &mut renderer,
        &config,
        &icons,
        dark,
        DESKTOP_WIDTH,
        DESKTOP_HEIGHT,
        DESKTOP_BOTTOM_MARGIN,
        DockSample {
            hover_index: Some(menu_index),
            cursor_offset: Point::default(),
            tooltip: false,
            drag: None,
            running: &running,
            unresolved: None,
            error: None,
            motion: MotionSample::SettledHover,
        },
        Some(MenuKind::Item(menu_index)),
    )?;
    menu_desktop.save_png(directory.join("05-dock-menu.png"))?;
    if let Some(closeup) = crop_around_dock(&menu_desktop, &menu_place, 1280, 560, 410) {
        closeup.save_png(directory.join("06-menu-closeup.png"))?;
    }

    // 7. Drag-and-drop reorder state with insertion marker.
    let (drag_desktop, _) = host.render_desktop_scene(
        &mut renderer,
        &config,
        &icons,
        dark,
        DESKTOP_WIDTH,
        DESKTOP_HEIGHT,
        DESKTOP_BOTTOM_MARGIN,
        DockSample {
            hover_index: Some(drag_index),
            cursor_offset: Point::default(),
            tooltip: false,
            drag: Some((drag_index, drag_target)),
            running: &running,
            unresolved: None,
            error: None,
            motion: MotionSample::Resting,
        },
        None,
    )?;
    drag_desktop.save_png(directory.join("07-dock-drag.png"))?;

    // 9. Unresolved badge + error bubble + 10. Error close-up.
    if let Some((error_config, error_id, error_index)) = make_error_config(&config) {
        let error_running = running_ids(&error_config);
        let (error_desktop, error_place) = host.render_desktop_scene(
            &mut renderer,
            &error_config,
            &icons,
            dark,
            DESKTOP_WIDTH,
            DESKTOP_HEIGHT,
            DESKTOP_BOTTOM_MARGIN,
            DockSample {
                hover_index: Some(error_index),
                cursor_offset: Point::default(),
                tooltip: false,
                drag: None,
                running: &error_running,
                unresolved: Some(error_id),
                error: Some("无法启动：目标路径已失效"),
                motion: MotionSample::SettledHover,
            },
            None,
        )?;
        error_desktop.save_png(directory.join("09-error-dark.png"))?;
        if let Some(closeup) = crop_around_dock(&error_desktop, &error_place, 1440, 420, 170) {
            closeup.save_png(directory.join("10-error-closeup.png"))?;
        }
    }

    // 28. Dock blank-area context menu.
    let (bg_menu_desktop, _) = host.render_desktop_scene(
        &mut renderer,
        &config,
        &icons,
        dark,
        DESKTOP_WIDTH,
        DESKTOP_HEIGHT,
        DESKTOP_BOTTOM_MARGIN,
        DockSample::resting(&running),
        Some(MenuKind::Background),
    )?;
    bg_menu_desktop.save_png(directory.join("28-dock-bg-menu.png"))?;

    // Background material variations.
    for (style, style_theme, filename, with_menu) in [
        (
            BackgroundStyle::LiquidLite,
            dark,
            "43-dock-liquid-lite-dark.png",
            false,
        ),
        (
            BackgroundStyle::ModernGlass,
            light,
            "44-dock-modern-light.png",
            false,
        ),
        (
            BackgroundStyle::Aurora,
            dark,
            "45-dock-aurora-dark.png",
            false,
        ),
        (
            BackgroundStyle::Aurora,
            light,
            "46-dock-aurora-light.png",
            false,
        ),
        (
            BackgroundStyle::Translucent,
            dark,
            "29-dock-fallback-dark.png",
            false,
        ),
        (
            BackgroundStyle::Crystal,
            dark,
            "38-dock-crystal-dark.png",
            false,
        ),
        (
            BackgroundStyle::ClearGlass,
            dark,
            "39-dock-clear-glass-dark.png",
            false,
        ),
        (
            BackgroundStyle::Transparent,
            dark,
            "40-dock-transparent-dark.png",
            false,
        ),
        (
            BackgroundStyle::LiquidGlass,
            dark,
            "41-dock-liquid-glass-dark.png",
            false,
        ),
        (
            BackgroundStyle::LiquidGlass,
            light,
            "42-dock-liquid-glass-light.png",
            false,
        ),
        (
            BackgroundStyle::Aurora,
            dark,
            "47-aurora-menu-dark.png",
            true,
        ),
        (
            BackgroundStyle::ModernGlass,
            light,
            "48-modern-menu-light.png",
            true,
        ),
    ] {
        let mut style_config = config.clone();
        style_config.appearance.background_style = style;
        if style == BackgroundStyle::LiquidGlass {
            style_config.appearance.corner_radius = 36.0;
            style_config.appearance.liquid_window_refraction = true;
            style_config.appearance.precise_liquid_refraction = true;
        }
        let (style_desktop, _) = host.render_desktop_scene(
            &mut renderer,
            &style_config,
            &icons,
            style_theme,
            DESKTOP_WIDTH,
            DESKTOP_HEIGHT,
            DESKTOP_BOTTOM_MARGIN,
            DockSample {
                hover_index: Some(if with_menu { menu_index } else { hover_index }),
                cursor_offset: Point::default(),
                tooltip: false,
                drag: None,
                running: &running,
                unresolved: None,
                error: None,
                motion: MotionSample::SettledHover,
            },
            with_menu.then_some(MenuKind::Item(menu_index)),
        )?;
        style_desktop.save_png(directory.join(filename))?;
    }

    // Motion & launch showcase gallery.
    render_motion_gallery(
        directory,
        &mut host,
        &mut renderer,
        &config,
        &icons,
        dark,
        &running,
        hover_index,
    )?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_motion_gallery(
    directory: &Path,
    host: &mut PreviewStageHost,
    renderer: &mut Renderer,
    config: &DockConfig,
    icons: &IconMap,
    theme: ResolvedTheme,
    running: &[u32],
    hover_index: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let palette = palette_for(config, theme);
    let hover_cases = [
        (
            HoverPreset::GlideZoom,
            MotionSample::SettledHover,
            Point::default(),
            "15-motion-glide-zoom.png",
            "Glide Zoom · 顺滑放大",
        ),
        (
            HoverPreset::Bounce,
            MotionSample::HoverFrames(15),
            Point::default(),
            "16-motion-bounce.png",
            "Bounce · 轻弹跃升",
        ),
        (
            HoverPreset::Wave,
            MotionSample::HoverFrames(7),
            Point::new(0.28, 0.0),
            "17-motion-wave.png",
            "Wave · 相邻波浪联动",
        ),
        (
            HoverPreset::FluidPress,
            MotionSample::Press(0.08),
            Point::default(),
            "18-motion-fluid-press.png",
            "Fluid Press · 按压下沉回弹",
        ),
        (
            HoverPreset::Glow,
            MotionSample::SettledHover,
            Point::default(),
            "19-motion-glow.png",
            "Glow · 悬浮光晕",
        ),
        (
            HoverPreset::Perspective,
            MotionSample::SettledHover,
            Point::new(0.32, -0.22),
            "20-motion-perspective.png",
            "Perspective · 3D 透视倾斜",
        ),
    ];

    let metrics = Metrics::new(
        &config.appearance,
        &config.behavior,
        &config.motion,
        PREVIEW_SCALE,
    );

    for (preset, sample_mode, offset_ratio, filename, title) in hover_cases {
        let mut preset_config = config.clone();
        preset_config.motion.hover_preset = preset;
        let cursor_offset =
            Point::new(metrics.icon * offset_ratio.x, metrics.icon * offset_ratio.y);
        let (mut desktop, _) = host.render_desktop_scene(
            renderer,
            &preset_config,
            icons,
            theme,
            MOTION_WIDTH,
            MOTION_HEIGHT,
            MOTION_BOTTOM_MARGIN,
            DockSample {
                hover_index: Some(hover_index),
                cursor_offset,
                tooltip: false,
                drag: None,
                running,
                unresolved: None,
                error: None,
                motion: sample_mode,
            },
            None,
        )?;
        draw_stage_badge(
            &mut desktop,
            renderer.fonts(),
            "HOVER PRESET",
            title,
            theme,
            palette.accent,
            PREVIEW_SCALE,
        );
        desktop.save_png(directory.join(filename))?;
    }

    let launch_cases = [
        (
            LaunchPreset::GlideLaunch,
            0.100,
            "21-launch-glide.png",
            "Glide Launch · 100 ms",
        ),
        (
            LaunchPreset::TripleBounce,
            0.100,
            "22-launch-triple-bounce.png",
            "Triple Bounce · 100 ms",
        ),
        (
            LaunchPreset::RippleLaunch,
            0.105,
            "23-launch-ripple.png",
            "Ripple Launch · 105 ms",
        ),
        (
            LaunchPreset::PulseLaunch,
            0.130,
            "24-launch-pulse.png",
            "Pulse Launch · 130 ms",
        ),
    ];

    for (preset, elapsed, filename, title) in launch_cases {
        let mut preset_config = config.clone();
        preset_config.motion.hover_preset = HoverPreset::GlideZoom;
        preset_config.motion.launch_preset = preset;
        let (mut desktop, _) = host.render_desktop_scene(
            renderer,
            &preset_config,
            icons,
            theme,
            MOTION_WIDTH,
            MOTION_HEIGHT,
            MOTION_BOTTOM_MARGIN,
            DockSample {
                hover_index: Some(hover_index),
                cursor_offset: Point::default(),
                tooltip: false,
                drag: None,
                running: &[],
                unresolved: None,
                error: None,
                motion: MotionSample::Launch(elapsed),
            },
            None,
        )?;
        draw_stage_badge(
            &mut desktop,
            renderer.fonts(),
            "LAUNCH PRESET",
            title,
            theme,
            palette.motion_accent,
            PREVIEW_SCALE,
        );
        desktop.save_png(directory.join(filename))?;
    }

    Ok(())
}

/// Manages optional live DWM window presentation + generated test backgrounds.
///
/// Field order matters: `presenter` drops BEFORE `stage` so DirectComposition
/// detaches from `dock_hwnd` prior to `DestroyWindow`.
struct LiveSession {
    presenter: DockPresenter,
    stage: LivePreviewStage,
}

struct PreviewStageHost {
    live: Option<LiveSession>,
    dark_desktop: Pixmap,
    light_desktop: Pixmap,
    dark_motion: Pixmap,
}

impl PreviewStageHost {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dark_desktop = test_background(DESKTOP_WIDTH, DESKTOP_HEIGHT, ResolvedTheme::Dark)
            .ok_or("failed to build dark preview wallpaper")?;
        let light_desktop = test_background(DESKTOP_WIDTH, DESKTOP_HEIGHT, ResolvedTheme::Light)
            .ok_or("failed to build light preview wallpaper")?;
        let dark_motion = test_background(MOTION_WIDTH, MOTION_HEIGHT, ResolvedTheme::Dark)
            .ok_or("failed to build motion preview wallpaper")?;

        let live = match LivePreviewStage::new() {
            Ok(stage) => {
                if stage.fits_canvas(DESKTOP_WIDTH, DESKTOP_HEIGHT)
                    && stage.fits_canvas(MOTION_WIDTH, MOTION_HEIGHT)
                {
                    match DockPresenter::new(stage.dock_hwnd()) {
                        Ok(presenter) => {
                            tracing::info!(
                                "Using live Windows DWM GlassBackdrop + DockPresenter capture"
                            );
                            Some(LiveSession { presenter, stage })
                        }
                        Err(error) => {
                            tracing::warn!(%error, "DockPresenter unavailable; using offscreen preview fallback");
                            None
                        }
                    }
                } else {
                    tracing::warn!(
                        "Monitor work area smaller than preview canvas; using offscreen preview fallback"
                    );
                    None
                }
            }
            Err(error) => {
                tracing::warn!(%error, "LivePreviewStage unavailable; using offscreen preview fallback");
                None
            }
        };

        Ok(Self {
            live,
            dark_desktop,
            light_desktop,
            dark_motion,
        })
    }

    fn wallpaper_for(&self, width: u32, height: u32, theme: ResolvedTheme) -> Pixmap {
        if width == DESKTOP_WIDTH && height == DESKTOP_HEIGHT {
            return match theme {
                ResolvedTheme::Dark => self.dark_desktop.clone(),
                ResolvedTheme::Light => self.light_desktop.clone(),
            };
        }
        if width == MOTION_WIDTH && height == MOTION_HEIGHT && theme == ResolvedTheme::Dark {
            return self.dark_motion.clone();
        }
        test_background(width, height, theme)
            .unwrap_or_else(|| Pixmap::new(width.max(1), height.max(1)).expect("pixmap"))
    }

    #[allow(clippy::too_many_arguments)]
    fn try_live_frame(
        &mut self,
        renderer: &mut Renderer,
        config: &DockConfig,
        prepared: &PreparedDock,
        placement: &FrostedDockPlacement,
        backdrop: &Pixmap,
        theme: ResolvedTheme,
        scale: f32,
        menu: Option<&PreparedMenu>,
    ) -> Option<Pixmap> {
        let live = self.live.as_mut()?;
        let (width, height) = (backdrop.width(), backdrop.height());
        let style = config.appearance.background_style;
        let glass = style.uses_native_backdrop().then(|| StageGlassSpec {
            live: config.appearance.liquid_window_refraction,
            precise: config.appearance.precise_liquid_refraction,
            x: placement.dock_rect.x.round() as i32,
            y: placement.dock_rect.y.round() as i32,
            width: placement.dock_rect.width.round().max(1.0) as u32,
            height: placement.dock_rect.height.round().max(1.0) as u32,
            radius: prepared.geometry.radius,
            style,
            dark: theme == ResolvedTheme::Dark,
            opacity: config.appearance.opacity,
            scale,
        });
        let menu_overlay = menu.map(|menu| StageMenuOverlay {
            x: menu.origin_x,
            y: menu.origin_y,
            width: menu.frame.pixmap.width(),
            height: menu.frame.pixmap.height(),
            rgba: menu.frame.pixmap.data(),
        });

        let arranged = live.stage.prepare_stage(StageArrangeSpec {
            canvas_width: width,
            canvas_height: height,
            background_rgba: backdrop.data(),
            dock_x: placement.origin_x,
            dock_y: placement.origin_y,
            dock_width: prepared.frame.width,
            dock_height: prepared.frame.height,
            glass,
            menu: menu_overlay,
        });

        if let Err(error) = arranged {
            tracing::warn!(%error, "live stage arrangement failed; switching to offscreen fallback");
            live.presenter.detach();
            self.live = None;
        } else {
            let mut presented = false;
            for _ in 0..8 {
                match live.presenter.present(
                    renderer,
                    &prepared.frame,
                    &[],
                    config.appearance.render_mode != dock_core::models::RenderMode::Cpu,
                ) {
                    Submission::Presented => {
                        presented = true;
                        break;
                    }
                    Submission::Busy => {
                        std::thread::sleep(Duration::from_millis(6));
                    }
                    Submission::Failed => break,
                }
            }
            if presented {
                match live.stage.flush_and_capture(live.presenter.gpu_active()) {
                    Ok(captured) => {
                        if let Some(size) = IntSize::from_wh(captured.width, captured.height)
                            && let Some(pixmap) = Pixmap::from_vec(captured.rgba, size)
                        {
                            return Some(pixmap);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "live DWM capture failed; switching to offscreen fallback");
                        live.presenter.detach();
                        self.live = None;
                    }
                }
            } else {
                tracing::warn!(
                    "DockPresenter failed to present live preview; using offscreen fallback"
                );
                live.presenter.detach();
                self.live = None;
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn render_desktop_scene(
        &mut self,
        renderer: &mut Renderer,
        config: &DockConfig,
        icons: &IconMap,
        theme: ResolvedTheme,
        width: u32,
        height: u32,
        bottom_margin: u32,
        sample: DockSample<'_>,
        menu_kind: Option<MenuKind>,
    ) -> Result<(Pixmap, FrostedDockPlacement), Box<dyn std::error::Error>> {
        let prepared = prepare_dock_sample(renderer, config, icons, theme, sample)
            .ok_or("failed to prepare dock frame")?;
        let placement = placement_for_dock_base(width, height, bottom_margin, prepared.layout.dock);

        let prepared_menu = menu_kind.and_then(|kind| {
            build_menu_overlay(
                renderer, &prepared, &placement, config, theme, width, height, kind,
            )
        });

        let backdrop = self.wallpaper_for(width, height, theme);

        let style = config.appearance.background_style;
        if let Some(pixmap) = self.try_live_frame(
            renderer,
            config,
            &prepared,
            &placement,
            &backdrop,
            theme,
            PREVIEW_SCALE,
            prepared_menu.as_ref(),
        ) {
            return Ok((pixmap, placement));
        }

        if style == BackgroundStyle::LiquidGlass {
            return Err("Liquid Glass requires an interactive Windows composition session".into());
        }
        // Offline layout preview for other themes.
        let dock_pixmap = renderer
            .render_frame_reusing(&prepared.frame)
            .ok_or("failed to render offscreen dock frame")?
            .clone();
        let (mut desktop, placement) = if style.uses_native_backdrop() {
            compose_frosted_dock_over(
                backdrop,
                bottom_margin,
                theme,
                style,
                config.appearance.opacity,
                PREVIEW_SCALE,
                prepared.layout.dock,
                prepared.geometry.radius,
                &dock_pixmap,
            )
        } else {
            compose_fallback_dock_over(backdrop, bottom_margin, prepared.layout.dock, &dock_pixmap)
        };
        if let Some(menu) = prepared_menu {
            dock_render::preview::overlay(
                &mut desktop,
                &menu.frame.pixmap,
                menu.origin_x,
                menu.origin_y,
            );
        }
        Ok((desktop, placement))
    }
}

#[derive(Debug, Clone, Copy)]
enum MenuKind {
    Item(usize),
    Background,
}

struct PreparedMenu {
    frame: MenuFrame,
    origin_x: i32,
    origin_y: i32,
}

#[allow(clippy::too_many_arguments)]
fn build_menu_overlay(
    renderer: &mut Renderer,
    dock: &PreparedDock,
    placement: &FrostedDockPlacement,
    config: &DockConfig,
    theme: ResolvedTheme,
    canvas_w: u32,
    canvas_h: u32,
    kind: MenuKind,
) -> Option<PreparedMenu> {
    let (entries, hovered, anchor_x, anchor_top) = match kind {
        MenuKind::Item(index) => {
            let item = config.items.get(index)?;
            let icon = dock.layout.icons.get(index)?;
            let entries = vec![
                MenuEntry::action("打开", MenuAction::Activate(item.id), MenuIcon::Open),
                MenuEntry::action(
                    "打开文件位置",
                    MenuAction::OpenLocation(item.id),
                    MenuIcon::Folder,
                ),
                MenuEntry::action(
                    "自定义图标...",
                    MenuAction::CustomizeIcon(item.id),
                    MenuIcon::Image,
                ),
                MenuEntry::Separator,
                MenuEntry::danger("从 Dock 移除", MenuAction::Remove(item.id), MenuIcon::Trash),
            ];
            let anchor_x = placement.origin_x as f32 + icon.center().x;
            let anchor_top = (placement.origin_y as f32 + icon.top())
                .min(placement.dock_rect.top())
                - 8.0 * PREVIEW_SCALE;
            (entries, Some(1), anchor_x, anchor_top)
        }
        MenuKind::Background => {
            let entries = vec![
                MenuEntry::action("设置...", MenuAction::OpenSettings, MenuIcon::Settings),
                MenuEntry::action("添加开始菜单", MenuAction::AddStartWidget, MenuIcon::Start),
                MenuEntry::action("添加分隔线", MenuAction::AddSeparator, MenuIcon::Separator),
                MenuEntry::action(
                    "添加商店应用...",
                    MenuAction::AddStoreApp,
                    MenuIcon::StoreApp,
                ),
                MenuEntry::action("添加系统项...", MenuAction::AddSystemItem, MenuIcon::Folder),
                MenuEntry::Separator,
                MenuEntry::danger("退出 Glide-Dock", MenuAction::Quit, MenuIcon::Power),
            ];
            let anchor_x = dock
                .layout
                .icons
                .iter()
                .rev()
                .nth(1)
                .map_or(placement.dock_rect.center().x, |sep| {
                    placement.origin_x as f32 + sep.center().x
                });
            let anchor_top = placement.dock_rect.top() - 8.0 * PREVIEW_SCALE;
            (entries, Some(2), anchor_x, anchor_top)
        }
    };

    let palette = palette_for(config, theme);
    let layout = renderer.menu_layout(&entries, PREVIEW_SCALE);
    let frame = renderer.render_menu(&MenuScene {
        entries: &entries,
        layout: &layout,
        hovered,
        pressed: None,
        palette,
    })?;

    let pad = 16.0 * PREVIEW_SCALE;
    let min_x = pad - layout.bubble.left();
    let max_x = (canvas_w as f32 - pad - layout.bubble.right()).max(min_x);
    let min_y = pad - layout.bubble.top();
    let max_y = (canvas_h as f32 - pad - layout.bubble.bottom()).max(min_y);

    let origin_x = (anchor_x - layout.bubble.center().x)
        .clamp(min_x, max_x)
        .round() as i32;
    let origin_y = (anchor_top - layout.bubble.bottom())
        .clamp(min_y, max_y)
        .round() as i32;

    Some(PreparedMenu {
        frame,
        origin_x,
        origin_y,
    })
}

#[derive(Debug, Clone, Copy)]
enum MotionSample {
    Resting,
    SettledHover,
    HoverFrames(usize),
    Press(f32),
    Launch(f32),
}

struct DockSample<'a> {
    hover_index: Option<usize>,
    cursor_offset: Point,
    tooltip: bool,
    drag: Option<(usize, usize)>,
    running: &'a [u32],
    unresolved: Option<u32>,
    error: Option<&'a str>,
    motion: MotionSample,
}

impl<'a> DockSample<'a> {
    fn resting(running: &'a [u32]) -> Self {
        Self {
            hover_index: None,
            cursor_offset: Point::default(),
            tooltip: false,
            drag: None,
            running,
            unresolved: None,
            error: None,
            motion: MotionSample::Resting,
        }
    }
}

struct PreparedDock {
    frame: DockFrame,
    geometry: DockGeometry,
    layout: FrameLayout,
}

/// Use the same foreground frame and an independent background window for
/// both filters. Compositor output only ever leaves this function as a result.
fn live_sample(
    host: &mut PreviewStageHost,
    renderer: &mut Renderer,
    config: &DockConfig,
    icons: &IconMap,
    precise: bool,
    covered: bool,
) -> Option<Pixmap> {
    const SCALE: f32 = 1.25;
    let theme = ResolvedTheme::Light;
    let mut scene = config.clone();
    let appearance = &mut scene.appearance;
    appearance.background_style = BackgroundStyle::LiquidGlass;
    appearance.opacity = 0.20;
    appearance.corner_radius = 32.0;
    appearance.liquid_window_refraction = true;
    appearance.precise_liquid_refraction = precise;
    let running = running_ids(&scene);
    let prepared = prepare_dock_sample_at_scale(
        renderer,
        &scene,
        icons,
        theme,
        DockSample::resting(&running),
        SCALE,
    )?;
    let width = prepared.layout.dock.width.ceil() as u32 + 128;
    let height = prepared.layout.dock.height.ceil() as u32 + 160;
    let mut background = diffusion_background(width, height)?;
    if covered {
        for row in background.pixels_mut().chunks_exact_mut(width as usize) {
            row[width as usize / 2..]
                .fill(tiny_skia::ColorU8::from_rgba(218, 220, 225, 255).premultiply());
        }
    }
    let placement = placement_for_dock_base(width, height, 80, prepared.layout.dock);
    host.try_live_frame(
        renderer,
        &scene,
        &prepared,
        &placement,
        &background,
        theme,
        SCALE,
        None,
    )
}

fn diffusion_background(width: u32, height: u32) -> Option<Pixmap> {
    let mut backdrop = test_background(width, height, ResolvedTheme::Dark)?;
    let bright = test_background(width, height, ResolvedTheme::Light)?;
    // A warm ribbon against a cool field reveals desaturation and sharp
    // lines leaking through the material, even on a single-color desktop.
    let shader = tiny_skia::LinearGradient::new(
        tiny_skia::Point::from_xy(width as f32 * 0.3, 0.),
        tiny_skia::Point::from_xy(width as f32 * 0.4, height as f32),
        [
            (0., [255, 47, 102, 222]),
            (0.37, [255, 87, 110, 208]),
            (0.50, [255, 175, 112, 214]),
            (0.51, [206, 87, 118, 74]),
            (0.67, [112, 64, 192, 62]),
            (1., [47, 188, 255, 0]),
        ]
        .map(|(t, [r, g, b, a])| {
            tiny_skia::GradientStop::new(t, tiny_skia::Color::from_rgba8(r, g, b, a))
        })
        .to_vec(),
        tiny_skia::SpreadMode::Pad,
        tiny_skia::Transform::identity(),
    )?;
    backdrop.fill_rect(
        tiny_skia::Rect::from_xywh(0., 0., width as f32, height as f32)?,
        &tiny_skia::Paint {
            shader,
            ..Default::default()
        },
        tiny_skia::Transform::identity(),
        None,
    );
    // A hard edge outside the lens makes it easy to see how much detail
    // survives behind the icons. The wallpaper is deterministic on every PC.
    for (row, light) in backdrop
        .pixels_mut()
        .chunks_exact_mut(width as usize)
        .zip(bright.pixels().chunks_exact(width as usize))
    {
        let split = width as usize * 63 / 100;
        row[split..].copy_from_slice(&light[split..]);
    }
    Some(backdrop)
}

fn prepare_dock_sample(
    renderer: &mut Renderer,
    config: &DockConfig,
    icons: &IconMap,
    theme: ResolvedTheme,
    sample: DockSample<'_>,
) -> Option<PreparedDock> {
    prepare_dock_sample_at_scale(renderer, config, icons, theme, sample, PREVIEW_SCALE)
}

fn prepare_dock_sample_at_scale(
    renderer: &mut Renderer,
    config: &DockConfig,
    icons: &IconMap,
    theme: ResolvedTheme,
    sample: DockSample<'_>,
    scale: f32,
) -> Option<PreparedDock> {
    let metrics = Metrics::new(&config.appearance, &config.behavior, &config.motion, scale);
    let geometry = DockGeometry::with_items(&config.items, &metrics);
    let mut engine = MotionEngine::new(MotionTuning::new(&config.behavior, &config.motion, true));
    let mut running_set = BTreeSet::new();
    for id in sample.running {
        running_set.insert(*id);
    }

    let cursor = sample.hover_index.and_then(|index| {
        geometry.slot_centers().get(index).map(|center| {
            Point::new(
                *center + sample.cursor_offset.x,
                geometry.content_base.center().y + sample.cursor_offset.y,
            )
        })
    });

    let snapshot = sample_motion(
        &mut engine,
        config,
        &geometry,
        &metrics,
        &running_set,
        sample.hover_index,
        cursor,
        sample.drag,
        sample.motion,
    );

    let layout = FrameLayout::compute_with_mode(
        &geometry,
        &metrics,
        &snapshot.layout_scales,
        snapshot.layout_mode,
    );
    let native_glass = config.appearance.background_style.uses_native_backdrop();

    let mut state = DockState {
        cursor,
        hovered: sample.hover_index,
        running: running_set,
        ..DockState::default()
    };
    if let Some(id) = sample.unresolved {
        state.unresolved.insert(id);
    }
    if sample.tooltip {
        state.tooltip.index = sample.hover_index;
    }

    let drag = sample.drag.and_then(|(index, target_logical)| {
        let icon = layout.icons.get(index)?;
        let (_, insertion_x) = dock_core::layout::drag_preview_slot_centers(
            &config.items,
            &geometry,
            &metrics,
            index,
            target_logical,
            false,
        );
        Some(DragVisual {
            index,
            cursor: Point::new(
                icon.center().x + 22.0 * scale,
                layout.dock.top() - 18.0 * scale,
            ),
            grab_dx: 16.0 * scale,
            insertion_x,
            active: true,
            removing: false,
        })
    });

    let scene = DockScene {
        config,
        metrics: &metrics,
        geometry: &geometry,
        layout: &layout,
        animations: &snapshot.icons,
        state: &state,
        palette: palette_for(config, theme),
        icons,
        native_glass,
        liquid_glint: cursor.map(|p| (p.x, 1.0)),
        tooltip_progress: if sample.tooltip { 1.0 } else { 0.0 },
        item_offset: 0,
        error: sample.error,
        error_progress: if sample.error.is_some() { 1.0 } else { 0.0 },
        drag,
    };

    let frame = renderer.prepare_frame(&scene);
    Some(PreparedDock {
        frame,
        geometry,
        layout,
    })
}

#[allow(clippy::too_many_arguments)]
fn sample_motion(
    engine: &mut MotionEngine,
    config: &DockConfig,
    geometry: &DockGeometry,
    metrics: &Metrics,
    running: &BTreeSet<u32>,
    hover_index: Option<usize>,
    cursor: Option<Point>,
    drag: Option<(usize, usize)>,
    mode: MotionSample,
) -> MotionSnapshot {
    let dt = 1.0 / 60.0;
    let mut now = 0.0;
    if let Some((from, insertion)) = drag {
        engine.set_drag(
            &config.items,
            geometry,
            metrics,
            Some((from, insertion, false)),
        );
    }
    let mut snapshot = engine.update(now, 0.0, &config.items, geometry, metrics, running);

    match mode {
        MotionSample::Resting => {
            if drag.is_some() {
                for _ in 0..35 {
                    now += f64::from(dt);
                    snapshot = engine.update(now, dt, &config.items, geometry, metrics, running);
                }
            }
        }
        MotionSample::SettledHover => {
            engine.set_pointer(0.0, cursor, hover_index);
            for _ in 0..45 {
                now += f64::from(dt);
                snapshot = engine.update(now, dt, &config.items, geometry, metrics, running);
            }
        }
        MotionSample::HoverFrames(frames) => {
            engine.set_pointer(0.0, cursor, hover_index);
            for _ in 0..frames.max(1) {
                now += f64::from(dt);
                snapshot = engine.update(now, dt, &config.items, geometry, metrics, running);
            }
        }
        MotionSample::Press(target_elapsed) => {
            if let Some(index) = hover_index
                && let Some(item) = config.items.get(index)
            {
                engine.set_pointer(0.0, cursor, Some(index));
                engine.pointer_down(0.0, item.id);
                while now < f64::from(target_elapsed) {
                    now += f64::from(dt);
                    snapshot = engine.update(now, dt, &config.items, geometry, metrics, running);
                }
            }
        }
        MotionSample::Launch(target_elapsed) => {
            if let Some(index) = hover_index
                && let Some(item) = config.items.get(index)
            {
                engine.set_pointer(0.0, None, None);
                engine.update(0.0, 0.0, &config.items, geometry, metrics, running);
                let id = item.id;
                engine.pointer_down(0.0, id);
                now = 0.075;
                engine.update(now, dt, &config.items, geometry, metrics, running);
                engine.pointer_up(now, id);
                engine.update(now, 0.0, &config.items, geometry, metrics, running);
                engine.begin_launch(now, id, true);
                while now < 0.075 + f64::from(target_elapsed) {
                    now += f64::from(dt);
                    snapshot = engine.update(now, dt, &config.items, geometry, metrics, running);
                }
            }
        }
    }

    snapshot
}

fn crop_around_dock(
    desktop: &Pixmap,
    placement: &FrostedDockPlacement,
    width: u32,
    height: u32,
    above_dock_px: i32,
) -> Option<Pixmap> {
    let dock = placement.dock_rect;
    let w = width.min(desktop.width());
    let h = height.min(desktop.height());
    let x = ((dock.center().x - w as f32 / 2.0).round() as i32)
        .clamp(0, (desktop.width().saturating_sub(w)) as i32);
    let y = ((dock.top().round() as i32 - above_dock_px).max(0))
        .min((desktop.height().saturating_sub(h)) as i32);
    crop_pixmap(desktop, x, y, w, h)
}

enum SlotCandidate<'a> {
    Shortcut(&'a [&'a str]),
    StoreAumid(&'a [&'a str]),
    Path(&'a [&'a str]),
}

struct AppSlotSpec<'a> {
    default_name: &'a str,
    fallback_path: &'a str,
    fallback_icon: ShowcaseIcon,
    candidates: &'a [SlotCandidate<'a>],
}

/// Discovers curated modern apps installed on this machine (Taskbar/Start Menu
/// `.lnk`, `AppsFolder` packaged apps, and standard install paths) and falls back
/// cleanly per-slot to freeform modern vector icons when absent or blocky.
fn build_auto_modern_dock() -> (DockConfig, IconMap) {
    let shortcuts = enumerate_shortcut_candidates();
    let store_apps = scan_store_apps().unwrap_or_default();

    let slots: &[AppSlotSpec<'_>] = &[
        AppSlotSpec {
            default_name: "文件资源管理器",
            fallback_path: "C:\\Showcase\\files.exe",
            fallback_icon: ShowcaseIcon::Files,
            candidates: &[SlotCandidate::Path(&["C:\\Windows\\explorer.exe"])],
        },
        AppSlotSpec {
            default_name: "Microsoft Edge",
            fallback_path: "C:\\Showcase\\browser.exe",
            fallback_icon: ShowcaseIcon::Browser,
            candidates: &[
                SlotCandidate::Shortcut(&["microsoft edge"]),
                SlotCandidate::Path(&[
                    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
                    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
                ]),
            ],
        },
        AppSlotSpec {
            default_name: "Google Chrome",
            fallback_path: "C:\\Showcase\\photos.exe",
            fallback_icon: ShowcaseIcon::Photos,
            candidates: &[
                SlotCandidate::Shortcut(&["google chrome", "mozilla firefox"]),
                SlotCandidate::Path(&[
                    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
                    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
                    "%LOCALAPPDATA%\\Google\\Chrome\\Application\\chrome.exe",
                ]),
                SlotCandidate::Shortcut(&["everything"]),
            ],
        },
        AppSlotSpec {
            default_name: "终端",
            fallback_path: "C:\\Showcase\\terminal.exe",
            fallback_icon: ShowcaseIcon::Terminal,
            candidates: &[
                SlotCandidate::StoreAumid(&["microsoft.windowsterminal"]),
                SlotCandidate::Shortcut(&["windows terminal", "wezterm", "alacritty"]),
            ],
        },
        AppSlotSpec {
            default_name: "开发工具",
            fallback_path: "C:\\Showcase\\code.exe",
            fallback_icon: ShowcaseIcon::Code,
            candidates: &[
                SlotCandidate::Shortcut(&["visual studio code", "cursor", "visual studio"]),
                SlotCandidate::Path(&[
                    "%LOCALAPPDATA%\\Programs\\Microsoft VS Code\\Code.exe",
                    "C:\\Program Files\\Microsoft VS Code\\Code.exe",
                ]),
                SlotCandidate::Shortcut(&["word", "obsidian", "notion"]),
            ],
        },
        AppSlotSpec {
            default_name: "音乐",
            fallback_path: "C:\\Showcase\\music.exe",
            fallback_icon: ShowcaseIcon::Music,
            candidates: &[
                SlotCandidate::Shortcut(&[
                    "网易云音乐",
                    "spotify",
                    "qq音乐",
                    "微信",
                    "wechat",
                    "qq",
                    "discord",
                ]),
                SlotCandidate::StoreAumid(&["spotifyab", "applemusic"]),
            ],
        },
        AppSlotSpec {
            default_name: "应用与工具",
            fallback_path: "C:\\Showcase\\notes.exe",
            fallback_icon: ShowcaseIcon::Notes,
            candidates: &[
                SlotCandidate::Shortcut(&["steam", "epic games launcher", "clash verge"]),
                SlotCandidate::StoreAumid(&["microsoft.windows.photos", "microsoft.windowsstore"]),
                SlotCandidate::Shortcut(&["powerpoint", "excel"]),
            ],
        },
    ];

    let settings_slot = AppSlotSpec {
        default_name: "设置",
        fallback_path: "C:\\Showcase\\settings.exe",
        fallback_icon: ShowcaseIcon::Settings,
        candidates: &[SlotCandidate::StoreAumid(&["microsoft.windowsstore"])],
    };

    let mut config = DockConfig::default();
    let mut icons = IconMap::new();
    icons.set_capacity(16);
    let mut used_targets = BTreeSet::new();

    let start_id = config.allocate_id();
    config
        .items
        .push(DockItem::widget(start_id, "开始菜单", "start_menu"));
    let sep_left = config.allocate_id();
    config.items.push(DockItem::separator(sep_left));

    for spec in slots {
        push_resolved_slot(
            spec,
            &shortcuts,
            &store_apps,
            &mut used_targets,
            &mut config,
            &mut icons,
        );
    }

    let sep_right = config.allocate_id();
    config.items.push(DockItem::separator(sep_right));

    // Reserve the right utility slot for Settings (modern vector gear unless
    // user-customizable freeform settings icon is resolved).
    push_resolved_slot(
        &settings_slot,
        &[],
        &[],
        &mut used_targets,
        &mut config,
        &mut icons,
    );

    (config, icons)
}

fn push_resolved_slot(
    spec: &AppSlotSpec<'_>,
    shortcuts: &[ShortcutCandidate],
    store_apps: &[StoreApp],
    used_targets: &mut BTreeSet<String>,
    config: &mut DockConfig,
    icons: &mut IconMap,
) {
    for candidate in spec.candidates {
        match candidate {
            SlotCandidate::Shortcut(keywords) => {
                for keyword in *keywords {
                    if let Some(matched) = find_shortcut(shortcuts, keyword) {
                        let shortcut_str = matched.shortcut_path.to_string_lossy().to_string();
                        let entry = resolve(&shortcut_str);
                        let dedup_key = entry.target_path.to_ascii_lowercase();
                        if used_targets.contains(&dedup_key) {
                            continue;
                        }
                        if let Some(pixmap) = extract_usable_icon_for_entry(
                            &entry.target_path,
                            entry.icon_location.as_deref(),
                            entry.launch_type,
                        ) {
                            used_targets.insert(dedup_key);
                            let id = config.allocate_id();
                            let mut item = entry.into_item(id);
                            item.display_name = matched.display_name.clone();
                            config.items.push(item);
                            icons.insert(id, pixmap);
                            return;
                        }
                    }
                }
            }
            SlotCandidate::StoreAumid(keywords) => {
                for keyword in *keywords {
                    if let Some(app) = store_apps
                        .iter()
                        .find(|a| a.aumid.to_ascii_lowercase().contains(keyword))
                    {
                        let dedup_key = app.aumid.to_ascii_lowercase();
                        if used_targets.contains(&dedup_key) {
                            continue;
                        }
                        if let Some(pixmap) =
                            extract_usable_icon_for_entry(&app.aumid, None, LaunchType::PackagedApp)
                        {
                            used_targets.insert(dedup_key);
                            let id = config.allocate_id();
                            let item = dock_platform_windows::ResolvedEntry::packaged_app(
                                app.display_name.clone(),
                                app.aumid.clone(),
                            )
                            .into_item(id);
                            config.items.push(item);
                            icons.insert(id, pixmap);
                            return;
                        }
                    }
                }
            }
            SlotCandidate::Path(raw_paths) => {
                for raw in *raw_paths {
                    let expanded = expand_environment(raw);
                    if !Path::new(&expanded).exists() {
                        continue;
                    }
                    let dedup_key = expanded.to_ascii_lowercase();
                    if used_targets.contains(&dedup_key) {
                        continue;
                    }
                    let mut entry = resolve(&expanded);
                    if entry.target_path.ends_with("explorer.exe") {
                        entry.display_name = spec.default_name.to_string();
                    }
                    if let Some(pixmap) = extract_usable_icon_for_entry(
                        &entry.target_path,
                        entry.icon_location.as_deref(),
                        entry.launch_type,
                    ) {
                        used_targets.insert(dedup_key);
                        let id = config.allocate_id();
                        let item = entry.into_item(id);
                        config.items.push(item);
                        icons.insert(id, pixmap);
                        return;
                    }
                }
            }
        }
    }

    // Slot not installed or icon unsuitable: use modern freeform fallback icon.
    let id = config.allocate_id();
    config.items.push(DockItem::application(
        id,
        spec.default_name,
        spec.fallback_path,
    ));
    if let Some(pixmap) = render_showcase_icon(spec.fallback_icon, 256) {
        icons.insert(id, pixmap);
    }
}

fn find_shortcut<'a>(
    shortcuts: &'a [ShortcutCandidate],
    keyword: &str,
) -> Option<&'a ShortcutCandidate> {
    let needle = keyword.to_ascii_lowercase();
    let is_noise = |name_lower: &str| {
        name_lower.contains("installer")
            || name_lower.contains("uninstall")
            || name_lower.contains("updater")
            || name_lower.contains("blend")
    };
    shortcuts
        .iter()
        .find(|s| {
            let name = s.display_name.to_ascii_lowercase();
            name == needle && !is_noise(&name)
        })
        .or_else(|| {
            shortcuts.iter().find(|s| {
                let name = s.display_name.to_ascii_lowercase();
                name.contains(&needle) && !is_noise(&name)
            })
        })
}

fn extract_usable_icon_for_entry(
    target_path: &str,
    icon_location: Option<&str>,
    launch_type: LaunchType,
) -> Option<Pixmap> {
    let mut candidates = Vec::new();
    if launch_type == LaunchType::PackagedApp {
        let aumid = target_path.trim();
        if !aumid.is_empty() {
            candidates.push(format!("shell:AppsFolder\\{aumid}"));
        }
    } else {
        if let Some(location) = icon_location
            && !location.trim().is_empty()
        {
            candidates.push(location.to_string());
        }
        if !target_path.trim().is_empty() {
            candidates.push(target_path.to_string());
        }
    }

    for path in candidates {
        if let Ok(image) = extract_icon(&path, 256)
            && is_usable_real_icon(&image)
            && let Some(pixmap) = icon_to_pixmap(image)
        {
            return Some(pixmap);
        }
    }
    None
}

fn is_usable_real_icon(image: &IconImage) -> bool {
    if image.width < 48 || image.height < 48 {
        return false;
    }
    let w = image.width as usize;
    let h = image.height as usize;
    let total = w * h;
    let (pixels, _) = image.rgba.as_chunks::<4>();
    if pixels.len() < total {
        return false;
    }
    let visible = pixels.iter().filter(|px| px[3] > 32).count();
    if visible * 10 < total {
        return false;
    }
    // Reject sharp unrounded legacy full-bleed square tiles where all 4 outer
    // corners are opaque. Modern freeform and rounded icons keep transparent corners.
    let corners = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)];
    let all_corners_opaque = corners.iter().all(|&(cx, cy)| pixels[cy * w + cx][3] > 200);
    !all_corners_opaque
}

fn running_ids(config: &DockConfig) -> Vec<u32> {
    config
        .items
        .iter()
        .filter(|item| item.kind == ItemKind::Application)
        .take(4)
        .map(|item| item.id)
        .collect()
}

fn primary_hover_index(config: &DockConfig) -> usize {
    let apps: Vec<usize> = config
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind == ItemKind::Application)
        .map(|(index, _)| index)
        .collect();
    apps.get(3).or_else(|| apps.first()).copied().unwrap_or(0)
}

fn secondary_hover_index(config: &DockConfig) -> usize {
    let apps: Vec<usize> = config
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind == ItemKind::Application)
        .map(|(index, _)| index)
        .collect();
    apps.get(1).or_else(|| apps.first()).copied().unwrap_or(0)
}

fn logical_drag_target(config: &DockConfig, drag_index: usize) -> usize {
    if drag_index > 0
        && config
            .items
            .get(drag_index - 1)
            .is_some_and(|item| item.kind == ItemKind::Application)
    {
        drag_index - 1
    } else {
        drag_index
    }
}

fn make_error_config(base: &DockConfig) -> Option<(DockConfig, u32, usize)> {
    let mut config = base.clone();
    let target_index = config
        .items
        .iter()
        .rposition(|item| item.kind == ItemKind::Application && item.display_name != "设置")?;
    let id = config.allocate_id();
    config.items[target_index] = DockItem {
        id,
        kind: ItemKind::File,
        launch_type: LaunchType::File,
        display_name: "损坏的快捷方式".to_string(),
        target_path: "C:\\ProgramData\\Missing\\broken-app.exe".to_string(),
        ..DockItem::default()
    };
    Some((config, id, target_index))
}

fn load_system_icons(config: &DockConfig) -> IconMap {
    let mut icons = IconMap::new();
    icons.set_capacity(config.items.len().max(16));
    for item in &config.items {
        if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
            continue;
        }
        let mut candidates: Vec<String> = Vec::new();
        if item.launch_type == LaunchType::PackagedApp {
            let aumid = item.target_path.trim();
            if !aumid.is_empty() {
                candidates.push(format!("shell:AppsFolder\\{aumid}"));
            }
        } else {
            if let Some(location) = &item.icon_location
                && !location.trim().is_empty()
            {
                candidates.push(location.clone());
            }
            if !item.target_path.trim().is_empty() {
                candidates.push(item.target_path.clone());
            }
        }
        let mut loaded = false;
        for path in candidates {
            match extract_icon(&path, 256) {
                Ok(image) => {
                    if let Some(pixmap) = icon_to_pixmap(image) {
                        icons.insert(item.id, pixmap);
                        loaded = true;
                        break;
                    }
                }
                Err(error) => {
                    tracing::debug!(%path, %error, "preview icon extraction failed");
                }
            }
        }
        if !loaded {
            tracing::warn!(name = item.display_name, "using generated placeholder icon");
        }
    }
    icons
}

fn icon_to_pixmap(image: IconImage) -> Option<Pixmap> {
    let size = IntSize::from_wh(image.width, image.height)?;
    Pixmap::from_vec(image.rgba, size)
}

fn palette_for(config: &DockConfig, theme: ResolvedTheme) -> Palette {
    Palette::for_theme(theme)
        .with_accent(config.appearance.accent)
        .with_material(config.appearance.background_style)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an unobstructed Windows desktop with composition"]
    fn verify_live_material() {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let _com = dock_platform_windows::ComGuard::sta();
        let out = std::env::var_os("GLIDE_GLASS_OUTPUT").expect("set GLIDE_GLASS_OUTPUT");
        let out = Path::new(&out);
        std::fs::create_dir_all(out).unwrap();
        let (config, pairs) = preview_config();
        let icons = build_showcase_icons(&pairs, 256);
        let mut renderer = Renderer::with_text_backend(Arc::new(NativeText::system()));
        renderer.set_start_style(StartMenuStyle::Windows11);
        let mut host = PreviewStageHost::new().unwrap();
        let mut render = |precise, covered, name| {
            let image = live_sample(&mut host, &mut renderer, &config, &icons, precise, covered)
                .expect("the native compositor stage must be available");
            image.save_png(out.join(name)).unwrap();
            image
        };
        let standard = render(false, false, "standard.png");
        let precise = render(true, false, "precise.png");
        let covered = render(true, true, "covered.png");
        let restored = render(true, false, "restored.png");
        let width = precise.width();
        let height = precise.height();
        let delta = |x, y, other: &Pixmap| {
            let a = precise.pixel(x, y).unwrap();
            let b = other.pixel(x, y).unwrap();
            a.red()
                .abs_diff(b.red())
                .max(a.green().abs_diff(b.green()))
                .max(a.blue().abs_diff(b.blue()))
        };
        let mut effect = 0;
        let mut response = [0_u8; 2];
        let mut drift = 0;
        let mut changed = 0;
        // Exclude the frame around the Dock, the corners and the halo
        // around the split. Count changed pixels to reject a single outlier.
        for y in 84..height - 84 {
            for x in 112..width - 112 {
                effect = effect.max(delta(x, y, &standard));
                drift = drift.max(delta(x, y, &restored));
                if x.abs_diff(width / 2) < 96 {
                    continue;
                }
                let side = usize::from(x >= width / 2);
                let change = delta(x, y, &covered);
                response[side] = response[side].max(change);
                if side == 1 && change > 40 {
                    changed += 1;
                }
            }
        }
        eprintln!(
            "filter delta={effect}, uncovered/covered={response:?}, changed pixels={changed}, residual={drift}"
        );
        assert!(effect > 5, "both filters produced the same image");
        assert!(response[0] <= 8, "overlay changed the opposite side");
        assert!(
            response[1] > 90 && changed > 500,
            "background failed to update"
        );
        assert!(drift <= 8, "overlay left a color cast after removal");
    }

    #[test]
    fn preview_config_is_valid_and_includes_widget_and_separators() {
        let (config, pairs) = preview_config();
        let mut normalized = config.clone();
        normalized.normalize();
        assert_eq!(normalized.items, config.items);
        assert_eq!(config.appearance.background_style, BackgroundStyle::Frosted);
        assert_eq!(config.items[0].kind, ItemKind::Widget);
        assert_eq!(
            config
                .items
                .iter()
                .filter(|item| item.kind == ItemKind::Separator)
                .count(),
            2
        );
        assert_eq!(pairs.len(), 8);
    }

    #[test]
    fn auto_modern_dock_builds_valid_layout_with_icons() {
        let (config, icons) = build_auto_modern_dock();
        let mut normalized = config.clone();
        normalized.normalize();
        assert_eq!(normalized.items, config.items);
        assert!(config.items.len() >= 10);
        for item in &config.items {
            if item.kind == ItemKind::Application {
                assert!(
                    icons.contains(item.id),
                    "missing icon for {}",
                    item.display_name
                );
            }
        }
    }

    #[test]
    fn demo_config_is_valid_and_non_empty() {
        let mut normalized = demo_config();
        normalized.normalize();
        assert!(!normalized.items.is_empty());
        assert_eq!(normalized.items[0].kind, ItemKind::Widget);
    }

    #[test]
    fn frosted_hover_preview_keeps_dock_rect_fixed_height() {
        let (config, pairs) = preview_config();
        let icons = build_showcase_icons(&pairs, 128);
        let mut renderer = Renderer::with_text_backend(Arc::new(NativeText::system()));
        let running = running_ids(&config);
        let resting = prepare_dock_sample(
            &mut renderer,
            &config,
            &icons,
            ResolvedTheme::Dark,
            DockSample::resting(&running),
        )
        .expect("resting");
        let hovered = prepare_dock_sample(
            &mut renderer,
            &config,
            &icons,
            ResolvedTheme::Dark,
            DockSample {
                hover_index: Some(primary_hover_index(&config)),
                cursor_offset: Point::default(),
                tooltip: false,
                drag: None,
                running: &running,
                unresolved: None,
                error: None,
                motion: MotionSample::SettledHover,
            },
        )
        .expect("hovered");
        assert!(hovered.layout.dock.width > resting.layout.dock.width);
        assert!((hovered.layout.dock.height - resting.layout.dock.height).abs() < 0.01);
        assert!((hovered.layout.dock.y - resting.layout.dock.y).abs() < 0.01);
        assert!((hovered.layout.dock.center().x - resting.layout.dock.center().x).abs() < 0.01);
        let hover_icon = hovered.layout.icons[primary_hover_index(&config)];
        assert!(hover_icon.top() < hovered.layout.dock.top());
    }

    #[test]
    fn clear_glass_hover_preview_keeps_dock_rect_fixed_and_borderless() {
        let (mut config, pairs) = preview_config();
        let icons = build_showcase_icons(&pairs, 128);
        let mut renderer = Renderer::with_text_backend(Arc::new(NativeText::system()));
        let running = running_ids(&config);

        for style in [
            BackgroundStyle::Translucent,
            BackgroundStyle::ClearGlass,
            BackgroundStyle::Transparent,
        ] {
            config.appearance.background_style = style;
            let hovered = prepare_dock_sample(
                &mut renderer,
                &config,
                &icons,
                ResolvedTheme::Dark,
                DockSample {
                    hover_index: Some(primary_hover_index(&config)),
                    cursor_offset: Point::default(),
                    tooltip: false,
                    drag: None,
                    running: &running,
                    unresolved: None,
                    error: None,
                    motion: MotionSample::SettledHover,
                },
            )
            .expect("hovered");
            assert!(hovered.layout.dock.width > hovered.geometry.dock_base.width);
            assert!((hovered.layout.dock.height - hovered.geometry.dock_base.height).abs() < 0.01);
            assert!((hovered.layout.dock.y - hovered.geometry.dock_base.y).abs() < 0.01);
            assert!(
                (hovered.layout.dock.center().x - hovered.geometry.dock_base.center().x).abs()
                    < 0.01
            );
            assert_eq!(
                hovered.frame.interactive_dock_backdrop.is_some(),
                style == BackgroundStyle::Transparent
            );
            assert!(!hovered.frame.commands.iter().any(|cmd| {
                matches!(
                    cmd,
                    dock_render::DrawCommand::Shadow { .. }
                        | dock_render::DrawCommand::Stroke { .. }
                )
            }));
        }

        config.appearance.background_style = BackgroundStyle::Crystal;
        let crystal = prepare_dock_sample(
            &mut renderer,
            &config,
            &icons,
            ResolvedTheme::Dark,
            DockSample {
                hover_index: Some(primary_hover_index(&config)),
                cursor_offset: Point::default(),
                tooltip: false,
                drag: None,
                running: &running,
                unresolved: None,
                error: None,
                motion: MotionSample::SettledHover,
            },
        )
        .expect("crystal hovered");
        assert!(crystal.frame.interactive_dock_backdrop.is_some());

        config.appearance.background_style = BackgroundStyle::LiquidGlass;
        let liquid = prepare_dock_sample(
            &mut renderer,
            &config,
            &icons,
            ResolvedTheme::Dark,
            DockSample {
                hover_index: Some(primary_hover_index(&config)),
                cursor_offset: Point::default(),
                tooltip: false,
                drag: None,
                running: &running,
                unresolved: None,
                error: None,
                motion: MotionSample::SettledHover,
            },
        )
        .expect("liquid hovered");
        assert!(liquid.frame.interactive_dock_backdrop.is_some());
        let (_, _, w, _) = dock_core::snapped_dock_bounds(liquid.layout.dock);
        let strokes: Vec<_> = liquid
            .frame
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                dock_render::DrawCommand::Gradient { rect, width, .. } if *width > 0. => {
                    Some(rect.width + width)
                }
                _ => None,
            })
            .collect();
        assert_eq!(strokes.len(), 3);
        for outer_width in strokes {
            assert!((outer_width - w as f32).abs() <= 0.55 * PREVIEW_SCALE);
        }
    }
}
