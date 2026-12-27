//! Dock application state machine: input → commands → state → pixels → config.

use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use dock_core::geometry::Point;
use dock_core::layout::{DockGeometry, FrameLayout, Metrics};
use dock_core::models::{
    BackgroundStyle, DockConfig, DockFont, DockLayer, HotkeyBinding, ItemKind, LaunchType,
};
use dock_core::settings_ipc::HotkeyStatusView;
use dock_core::theme::{Palette, ResolvedTheme, ThemeMode};
use dock_core::{DockState, FontCatalogEntry, MotionEngine, MotionTuning};
use dock_platform_windows::{
    DockZPlacement, GlassBackdrop, HotkeyRegistration, IconCache, IconImage, IconService,
    InstalledIconPack, MonitorMetrics, PlatformError, RecycleService, ResolveService,
    StoreAppService, SystemItemService, TrayIcon, WallpaperService, WindowTracker, WorkArea,
    accept_files, animations_enabled, is_foreground_fullscreen_on, is_low_integrity,
    is_remote_path, load_font_catalog, metrics_for_window, prefers_light_theme, release_mouse,
    scan_installed_icon_packs, set_window_activatable, set_window_visible, windows_build,
};
use dock_render::icons::IconMap;
use dock_render::{HitShape, Renderer, StartMenuStyle};
use dock_storage::{ConfigStore, LoadOutcome, StorageError};
use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::{HWND, LPARAM, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VIRTUAL_KEY};
use windows::Win32::UI::WindowsAndMessaging::{PostQuitMessage, WM_APP};

mod diagnostics;
mod frame_stats;
mod input;
mod items;
mod menu;
mod render;
mod running;
mod settings;
mod startup;
mod tray_menu;

use frame_stats::FrameStats;
use menu::{MenuView, MenuWindowPool};
use settings::SettingsHost;
use tray_menu::TrayMenuView;

/// Mouse leave notification (defined in Win32::UI::Controls).
const WM_MOUSELEAVE: u32 = 0x02A3;
pub const WM_APP_OPEN_SETTINGS: u32 = WM_APP + 8;
pub const WM_APP_ENSURE_TRAY: u32 = WM_APP + 9;
pub(crate) const WM_APP_FONT_MANAGE: u32 = WM_APP + 10;
pub(crate) const WM_APP_SETTINGS_COMMAND: u32 = WM_APP + 7;
pub(crate) const WM_APP_DIAGNOSTICS: u32 = WM_APP + 18;
pub(crate) const WM_APP_RUNNING_READY: u32 = WM_APP + 16;
pub(crate) const WM_APP_ICON_MANAGE: u32 = WM_APP + 20;
pub(crate) const WM_APP_ICON_PICKED: u32 = WM_APP + 21;
pub(crate) const WM_APP_ANNOUNCEMENTS: u32 = WM_APP + 23;

const TIMER_TOOLTIP: usize = 2;
const TIMER_SAVE: usize = 3;
const TIMER_ERROR: usize = 4;
const TIMER_MENU: usize = 5;
const TIMER_RUNNING: usize = 6;
const TIMER_TRAY_RETRY: usize = 8;
const TIMER_IDLE_TRIM: usize = 9;
const TIMER_CACHE_TRIM: usize = 10;
const TIMER_AUTO_HIDE: usize = 11;
const TIMER_EDGE_POLL: usize = 12;
const TIMER_DISPLAY_SYNC: usize = 13;
const TIMER_RECYCLE_POLL: usize = 14;
const TIMER_GLASS_RETRY: usize = 15;
const TIMER_STARTUP: usize = 16;
const TIMER_LAUNCH_WAIT: usize = 17;
const TIMER_GPU_RETRY: usize = 18;
const TIMER_LONG_HIDDEN_TRIM: usize = 19;
const TIMER_LENS_SYNC: usize = 20;
const TIMER_SNAP_WATCH: usize = 21;
/// Interval for re-reading Recycle Bin contents while a bin entry is pinned.
const RECYCLE_POLL_MS: u32 = 5_000;
const CACHE_TRIM_DELAY_MS: u32 = 5_000;
const IDLE_TRIM_DELAY_MS: u32 = 15_000;
const LONG_HIDDEN_TRIM_DELAY_MS: u32 = 60_000;
const EDGE_POLL_MS: u32 = 100;
const DISPLAY_SYNC_DEBOUNCE_MS: u32 = 180;
const EDGE_DWELL_SECS: f32 = 0.10;
const EDGE_WAKE_GRACE_SECS: f32 = 0.45;
const EDGE_REWAKE_COOLDOWN_SECS: f32 = 0.28;
const HOTKEY_TOGGLE_ID: i32 = 1;

const MENU_POLL_MS: u32 = 60;
/// Coalesces the burst of WinEvent notifications produced while an
/// application opens (create/show/child events arrive in quick succession).
const RUNNING_DEBOUNCE_MS: u32 = 80;
/// Backstop for a menu left open while the user does something else. The
/// foreground comparison normally closes it earlier.
const MENU_TIMEOUT_SECS: f64 = 30.0;
const TOOLTIP_DELAY_MS: u32 = 420;
const SAVE_DEBOUNCE_MS: u32 = 300;
const ERROR_LIFETIME_MS: u32 = 2_600;
const DRAG_THRESHOLD_DIP: f32 = 8.0;
const DRAG_REMOVE_GAP_DIP: f32 = 24.0;

/// Cached wallpaper strip covering the dock's full horizontal stretch range.
pub(in crate::app) struct CachedLiquidWallpaper {
    pub(in crate::app) pixels: Arc<Pixmap>,
    pub(in crate::app) crop_origin: (i32, i32),
    pub(in crate::app) band_rect_screen: (i32, i32, u32, u32),
    pub(in crate::app) generation: u64,
}

/// Errors raised while assembling the app.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Platform initialization failed.
    #[error("{0}")]
    Platform(#[from] PlatformError),
    /// Configuration load failed.
    #[error("{0}")]
    Storage(#[from] StorageError),
}

/// The complete dock application.
pub struct DockApp {
    hwnd: HWND,
    presenter: crate::presenter::DockPresenter,
    hit_shapes: Vec<HitShape>,
    presented_ids: Vec<u32>,
    presented_offset: usize,
    presented_clip: Option<f32>,
    presented_slide: i32,
    presented_dock_bounds: Option<(i32, i32, u32, u32)>,
    presented_glint: Option<(i32, u8)>,
    pending_mouse_move: Option<Point>,
    failed_frames: u8,
    retire_glass: bool,
    pending_glass: Option<GlassBackdrop>,
    menu_failures: u8,
    /// Window region currently applied to `hwnd`, as `[left, top, right, bottom]`.
    input_region: Option<[i32; 4]>,
    #[cfg(test)]
    fail_input_region: bool,
    renderer: Renderer,
    store: ConfigStore,
    config_writer: ConfigWriter,
    config: DockConfig,
    state: DockState,
    metrics: Metrics,
    geometry: DockGeometry,
    layout: FrameLayout,
    layout_buffer: Vec<dock_core::Rect>,
    viewport_offset: usize,
    visible_item_count: usize,
    snapshot: dock_core::MotionSnapshot,
    drag_insertion_x: Option<f32>,
    motion: MotionEngine,
    animation_epoch: Instant,
    system_animations: bool,
    tooltip_spring: dock_core::ScalarSpring,
    error_spring: dock_core::ScalarSpring,
    menu_spring: dock_core::ScalarSpring,
    reveal_spring: dock_core::ScalarSpring,
    liquid_glint_x: dock_core::ScalarSpring,
    liquid_glint_opacity: dock_core::ScalarSpring,
    dock_motion_active: bool,
    palette: Palette,
    theme: ResolvedTheme,
    active_dock_font: DockFont,
    active_dock_font_en: DockFont,
    font_catalog: Vec<FontCatalogEntry>,
    font_catalog_loaded: bool,
    font_catalog_version: u64,
    icon_packs: Vec<InstalledIconPack>,
    icon_packs_loaded: bool,
    icons: IconMap,
    icon_cache: Option<IconCache>,
    icon_service: OnceCell<IconService>,
    icon_generation: u64,
    requested_icon_size: u32,
    next_icon_slot: Option<usize>,
    icons_suspended: bool,
    resolve_service: OnceCell<ResolveService>,
    unresolved_gen: u64,
    device_profile: OnceCell<dock_platform_windows::DeviceProfile>,
    static_diagnostics: Option<diagnostics::StaticDiagnostics>,
    working_set_buf: Vec<usize>,
    diagnostics_rx: Option<std::sync::mpsc::Receiver<diagnostics::Sample>>,
    diagnostics_cache: dock_core::settings_ipc::SettingsDiagnosticsView,
    copy_report: bool,
    monitor: MonitorMetrics,
    frames: crate::render_loop::FrameScheduler,
    frame_stats: Option<FrameStats>,
    tooltip_timer: bool,
    save_timer: bool,
    error_timer: bool,
    running_timer: bool,
    tray_retry_timer: bool,
    cache_trim_timer: bool,
    idle_trim_timer: bool,
    long_hidden_trim_timer: bool,
    last_working_set_trim: Option<Instant>,
    auto_hide_timer: bool,
    edge_poll_timer: bool,
    display_sync_timer: bool,
    lens_sync_timer: bool,
    last_lens_sync: Option<Instant>,
    snap: input::snap::SnapState,
    launch_wait_timer: bool,
    gpu_retry_timer: bool,
    gpu_busy_streak: u8,
    startup: startup::Startup,
    shell_changed: bool,
    monitor_changed: bool,
    shell_z_pending: bool,
    last_stack_check: Option<Instant>,
    dock_dirty: bool,
    tray_retry_index: usize,
    error_message: Option<String>,
    menu: Option<MenuView>,
    menu_pool: Option<MenuWindowPool>,
    menu_pressed: Option<usize>,
    menu_right_down: bool,
    menu_opened_at: Option<f64>,
    menu_foreground: Option<HWND>,
    window_visible: bool,
    layer_placement: DockZPlacement,
    dock_hidden: bool,
    manual_hidden: bool,
    summoned: bool,
    summoned_interacted: bool,
    prev_foreground: Option<HWND>,
    click_prev_foreground: Option<HWND>,
    fullscreen_active: bool,
    edge_dwell_since: Option<Instant>,
    edge_wake_grace_until: Option<Instant>,
    hide_cursor_pos: Option<POINT>,
    last_hide_at: Option<Instant>,
    hotkeys_suspended: bool,
    toggle_hotkey_reg: Option<HotkeyRegistration>,
    registered_toggle_hotkey: Option<HotkeyBinding>,
    toggle_hotkey_status: HotkeyStatusView,
    window_origin: (i32, i32),
    mouse_tracked: bool,
    glass: Option<GlassBackdrop>,
    native_glass: bool,
    glass_failed: bool,
    glass_retry_timer: bool,
    glass_retry_index: usize,
    glass_z_sync_queued: bool,
    glass_z_repair_streak: u8,
    last_glass_z_repair: Option<Instant>,
    wallpaper_service: OnceCell<WallpaperService>,
    liquid_wallpaper: Option<CachedLiquidWallpaper>,
    liquid_wallpaper_gen: u64,
    wallpaper_screen: Option<WorkArea>,
    wallpaper_request: Option<(WorkArea, (i32, i32, u32, u32))>,
    liquid_wallpaper_blocked: bool,
    settings: SettingsHost,
    updater: crate::update::UpdateService,
    announcements: crate::announcements::AnnouncementService,
    font_service: OnceCell<crate::font_manager::FontManageService>,
    icon_manage_service: OnceCell<crate::icon_manager::IconManageService>,
    icon_picker_service: OnceCell<crate::icon_manager::IconPickerService>,
    tray: Option<TrayIcon>,
    tray_menu: Option<TrayMenuView>,
    _window_tracker: Option<WindowTracker>,
    running_scan: Option<running::RunningScan>,
    launcher: OnceCell<crate::launcher::LauncherService>,
    store_apps: OnceCell<StoreAppService>,
    store_scan_pending: bool,
    pending_store_insert_at: Option<usize>,
    system_items: OnceCell<SystemItemService>,
    system_scan_pending: bool,
    pending_system_insert_at: Option<usize>,
    recycle: OnceCell<RecycleService>,
    recycle_poll_timer: bool,
    read_only: bool,
    read_only_warned: bool,
    persist: bool,
    shutdown_done: bool,
}

impl DockApp {
    /// Builds the application, creates the surface and renders the first frame.
    pub fn new(
        hwnd: HWND,
        store: ConfigStore,
        outcome: LoadOutcome,
        show: bool,
        persist: bool,
    ) -> Result<Self, AppError> {
        for warning in &outcome.warnings {
            tracing::warn!("{warning}");
        }
        if let Some(backup) = &outcome.backup {
            tracing::warn!(path = %backup.display(), "corrupt configuration backed up");
        }

        let config = outcome.config;
        let monitor = metrics_for_window(hwnd);
        let theme = resolve_theme(config.appearance.theme);
        let palette = palette_for(&config, theme);
        let (metrics, max_visible) = Self::fit_for_config(&config, monitor);
        let visible_item_count = config.items.len().min(max_visible);
        let geometry = DockGeometry::with_items(&config.items[..visible_item_count], &metrics);
        let scales = vec![1.0; visible_item_count];
        let layout = FrameLayout::compute(&geometry, &metrics, &scales);
        let system_animations = animations_enabled();
        let motion = MotionEngine::new(MotionTuning::new(
            &config.behavior,
            &config.motion,
            system_animations,
        ));
        let presenter = crate::presenter::DockPresenter::new(hwnd)?;
        let icon_cache = persist.then(|| IconCache::new(dock_storage::icon_cache_dir()));
        let window_tracker = WindowTracker::install(hwnd);
        let updater = crate::update::UpdateService::new(persist, hwnd.0 as isize);
        let announcements = crate::announcements::AnnouncementService::new(
            persist,
            hwnd.0 as isize,
            updater.snapshot().route_mode,
        );
        let dock_font = config.appearance.dock_font.clone();
        let dock_font_en = config.appearance.dock_font_en.clone();
        let needs_font_catalog =
            !dock_font.is_system() || (!dock_font_en.is_system() && !dock_font_en.is_follow_zh());
        let font_catalog = if needs_font_catalog {
            load_font_catalog()
        } else {
            Vec::new()
        };
        let font_catalog_loaded = needs_font_catalog;
        let font_catalog_version = u64::from(needs_font_catalog);
        let needs_icon_packs = persist && !config.appearance.icon_pack.is_empty();
        let icon_packs = if needs_icon_packs {
            scan_installed_icon_packs(&dock_storage::icon_packs_dir())
        } else {
            Vec::new()
        };
        let icon_packs_loaded = needs_icon_packs;
        let mut renderer = Renderer::with_text_backend(Arc::new(
            crate::text::NativeText::for_dock_fonts(&dock_font, &dock_font_en, &font_catalog),
        ));
        let build = windows_build();
        if persist {
            let target = hwnd.0 as isize;
            renderer.enable_async_liquid(move || unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(HWND(target as *mut _)),
                    dock_platform_windows::WM_APP_WALLPAPER_READY,
                    windows::Win32::Foundation::WPARAM(0),
                    LPARAM(0),
                );
            });
        }
        renderer.set_start_style(if build == 0 || build >= 22000 {
            StartMenuStyle::Windows11
        } else {
            StartMenuStyle::Windows10
        });

        let config_writer = ConfigWriter::new(store.clone());
        let mut app = Self {
            hwnd,
            presenter,
            hit_shapes: Vec::new(),
            presented_ids: Vec::new(),
            presented_offset: 0,
            presented_clip: None,
            presented_slide: 0,
            presented_dock_bounds: None,
            presented_glint: None,
            pending_mouse_move: None,
            failed_frames: 0,
            retire_glass: false,
            pending_glass: None,
            menu_failures: 0,
            input_region: None,
            #[cfg(test)]
            fail_input_region: false,
            renderer,
            store,
            config_writer,
            config,
            state: DockState::default(),
            metrics,
            geometry,
            layout,
            layout_buffer: Vec::new(),
            viewport_offset: 0,
            visible_item_count,
            snapshot: Default::default(),
            drag_insertion_x: None,
            motion,
            animation_epoch: Instant::now(),
            system_animations,
            tooltip_spring: dock_core::ScalarSpring::new(0.0, 520.0, 0.86),
            error_spring: dock_core::ScalarSpring::new(0.0, 430.0, 0.86),
            menu_spring: dock_core::ScalarSpring::new(0.0, 540.0, 0.84),
            reveal_spring: dock_core::ScalarSpring::new(1.0, 480.0, 0.88),
            liquid_glint_x: dock_core::ScalarSpring::new(0.5, 280.0, 0.86),
            liquid_glint_opacity: dock_core::ScalarSpring::new(0.0, 340.0, 0.88),
            dock_motion_active: false,
            palette,
            theme,
            active_dock_font: dock_font,
            active_dock_font_en: dock_font_en,
            font_catalog,
            font_catalog_loaded,
            font_catalog_version,
            icon_packs,
            icon_packs_loaded,
            icons: IconMap::new(),
            icon_cache,
            icon_service: OnceCell::new(),
            icon_generation: 0,
            requested_icon_size: Self::desired_icon_size(&metrics),
            next_icon_slot: None,
            icons_suspended: false,
            resolve_service: OnceCell::new(),
            unresolved_gen: 0,
            device_profile: OnceCell::new(),
            static_diagnostics: None,
            working_set_buf: Vec::new(),
            diagnostics_rx: None,
            diagnostics_cache: Default::default(),
            copy_report: false,
            monitor,
            frames: crate::render_loop::FrameScheduler::new(hwnd, monitor.refresh_hz),
            frame_stats: FrameStats::from_env(),
            tooltip_timer: false,
            save_timer: false,
            error_timer: false,
            running_timer: false,
            tray_retry_timer: false,
            cache_trim_timer: false,
            idle_trim_timer: false,
            long_hidden_trim_timer: false,
            last_working_set_trim: None,
            auto_hide_timer: false,
            edge_poll_timer: false,
            display_sync_timer: false,
            lens_sync_timer: false,
            last_lens_sync: None,
            snap: Default::default(),
            launch_wait_timer: false,
            gpu_retry_timer: false,
            gpu_busy_streak: 0,
            startup: startup::Startup::default(),
            shell_changed: false,
            monitor_changed: false,
            shell_z_pending: false,
            last_stack_check: None,
            dock_dirty: true,
            tray_retry_index: 0,
            error_message: None,
            menu: None,
            menu_pool: None,
            menu_pressed: None,
            menu_right_down: false,
            menu_opened_at: None,
            menu_foreground: None,
            window_visible: false,
            layer_placement: DockZPlacement::Desktop,
            dock_hidden: false,
            manual_hidden: false,
            summoned: false,
            summoned_interacted: false,
            prev_foreground: None,
            click_prev_foreground: None,
            fullscreen_active: false,
            edge_dwell_since: None,
            edge_wake_grace_until: None,
            hide_cursor_pos: None,
            last_hide_at: None,
            hotkeys_suspended: false,
            toggle_hotkey_reg: None,
            registered_toggle_hotkey: None,
            toggle_hotkey_status: HotkeyStatusView::default(),
            window_origin: (0, 0),
            mouse_tracked: false,
            glass: None,
            native_glass: false,
            glass_failed: false,
            glass_retry_timer: false,
            glass_retry_index: 0,
            glass_z_sync_queued: false,
            glass_z_repair_streak: 0,
            last_glass_z_repair: None,
            wallpaper_service: OnceCell::new(),
            liquid_wallpaper: None,
            liquid_wallpaper_gen: 0,
            wallpaper_request: None,
            wallpaper_screen: None,
            liquid_wallpaper_blocked: false,
            settings: SettingsHost::default(),
            updater,
            announcements,
            font_service: OnceCell::new(),
            icon_manage_service: OnceCell::new(),
            icon_picker_service: OnceCell::new(),
            tray: None,
            tray_menu: None,
            _window_tracker: window_tracker,
            running_scan: None,
            launcher: OnceCell::new(),
            store_apps: OnceCell::new(),
            store_scan_pending: false,
            pending_store_insert_at: None,
            system_items: OnceCell::new(),
            system_scan_pending: false,
            pending_system_insert_at: None,
            recycle: OnceCell::new(),
            recycle_poll_timer: false,
            read_only: outcome.read_only,
            read_only_warned: false,
            persist,
            shutdown_done: false,
        };

        app.schedule_unresolved_check();
        app.apply_window_layout(false);
        app.rebuild_running_targets();
        if is_low_integrity() {
            tracing::warn!(
                "Glide-Dock is running at Low integrity; child applications may fail to start"
            );
            if show {
                app.set_error(
                    "低完整性运行：应用可能无法启动，请将 Glide-Dock 移到桌面等普通目录"
                        .to_string(),
                );
            }
        }
        if show {
            app.refresh_fullscreen_state();
            app.sync_hotkeys(false);
        }
        accept_files(hwnd);

        if outcome.migrated && !outcome.read_only {
            app.save_now();
            app.upgrade_legacy_shortcuts();
        }
        Ok(app)
    }

    pub(crate) fn log_startup_header(&self, launch_reason: &str) {
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            launch_reason,
            os_build = windows_build(),
            dpi = self.monitor.dpi_scale,
            refresh_hz = self.monitor.refresh_hz,
            layer = ?self.config.appearance.layer,
            background_style = ?self.config.appearance.background_style,
            liquid_window_refraction = self.config.appearance.liquid_window_refraction,
            auto_hide = self.config.behavior.auto_hide,
            auto_hide_mode = ?self.config.behavior.auto_hide_mode,
            gpu_acceleration = self.config.appearance.gpu_acceleration,
            low_integrity = is_low_integrity(),
            elevated = dock_platform_windows::is_elevated(),
            items = self.config.items.len(),
            "startup session initialized"
        );
    }

    /// Installs the tray before revealing the Dock so shell events during startup
    /// are never missed while the initial reveal and smart-hide decision settle.
    pub fn present_and_show_initial(
        &mut self,
        desktop: Option<dock_platform_windows::DesktopReadinessReport>,
    ) {
        if self.window_visible || !self.persist {
            return;
        }
        self.sync_window_activatable();
        self.sync_recycle_poll_timer();
        let tray = TrayIcon::install(self.hwnd);
        let installed = tray.is_installed();
        self.tray = Some(tray);
        if !installed {
            self.schedule_tray_retry();
        }
        self.start_initial_display(desktop);
        self.check_startup_privilege_notice();
    }

    pub(super) fn icon_service(&self) -> &IconService {
        self.icon_service.get_or_init(|| {
            let service = IconService::with_cache_dir(
                self.hwnd,
                self.icon_cache
                    .as_ref()
                    .map(|cache| cache.dir().to_path_buf()),
            );
            service.set_generation(self.icon_generation);
            service
        })
    }

    pub(super) fn wallpaper_service(&self) -> &WallpaperService {
        self.wallpaper_service
            .get_or_init(|| WallpaperService::spawn(self.hwnd))
    }

    pub(super) fn font_service(&self) -> &crate::font_manager::FontManageService {
        self.font_service.get_or_init(|| {
            let route = self.updater.snapshot().route_mode;
            crate::font_manager::FontManageService::new(self.hwnd.0 as isize, route)
        })
    }

    pub(super) fn icon_manage_service(&self) -> &crate::icon_manager::IconManageService {
        self.icon_manage_service.get_or_init(|| {
            crate::icon_manager::IconManageService::new(
                self.hwnd.0 as isize,
                self.config.appearance.icon_pack.clone(),
            )
        })
    }

    pub(super) fn icon_picker_service(&self) -> &crate::icon_manager::IconPickerService {
        self.icon_picker_service
            .get_or_init(|| crate::icon_manager::IconPickerService::new(self.hwnd.0 as isize))
    }

    pub(super) fn uses_custom_dock_fonts(&self) -> bool {
        !self.active_dock_font.is_system()
            || (!self.active_dock_font_en.is_system() && !self.active_dock_font_en.is_follow_zh())
    }

    fn now(&self) -> f64 {
        self.animation_epoch.elapsed().as_secs_f64()
    }

    fn visible_items(&self) -> &[dock_core::DockItem] {
        let start = self.viewport_offset.min(self.config.items.len());
        let end = start
            .saturating_add(self.visible_item_count)
            .min(self.config.items.len());
        &self.config.items[start..end]
    }

    fn to_visible_slot(&self, global_index: usize) -> Option<usize> {
        let slot = global_index.checked_sub(self.viewport_offset)?;
        (slot < self.visible_item_count && slot < self.layout.icons.len()).then_some(slot)
    }

    fn items_overflow(&self) -> bool {
        self.config.items.len() > self.visible_item_count
    }

    fn motion_tuning(&self) -> MotionTuning {
        MotionTuning::new(
            &self.config.behavior,
            &self.config.motion,
            self.system_animations,
        )
    }

    fn reset_glint(&mut self) {
        self.liquid_glint_opacity.set_target(0.0);
        self.liquid_glint_opacity.settle();
        self.liquid_glint_x.set_target(0.5);
        self.liquid_glint_x.settle();
    }

    fn apply_motion_config(&mut self) {
        let tuning = self.motion_tuning();
        self.motion.apply_config(tuning, self.now());
        if !tuning.enabled {
            self.reset_glint();
        }
    }

    fn set_theme(&mut self, theme: ThemeMode) {
        if self.config.appearance.theme == theme {
            return;
        }
        self.config.appearance.theme = theme;
        self.theme = resolve_theme(theme);
        self.palette = palette_for(&self.config, self.theme);
        self.update_native_glass();
        self.mark_dirty();
        self.save_now();
        self.sync_settings_values();
        self.animate();
    }

    pub(super) fn set_background_style(&mut self, style: BackgroundStyle) {
        if self.config.appearance.background_style == style {
            return;
        }
        self.config.appearance.background_style = style;
        self.reset_glint();
        self.refresh_glass_state();
        self.sync_liquid_wallpaper(false);
        self.update_native_glass();
        self.mark_dirty();
        self.save_now();
        self.sync_settings_values();
        self.animate();
    }

    fn set_layer(&mut self, layer: DockLayer) {
        if self.config.appearance.layer == layer {
            return;
        }
        self.config.appearance.layer = layer;
        self.manual_hidden = false;
        self.sync_window_activatable();
        self.apply_dock_layer_with_force(true);
        self.sync_auto_hide_state();
        self.sync_edge_poll_timer();
        self.save_now();
        self.sync_settings_values();
        self.animate();
    }

    pub(super) fn sync_window_activatable(&self) {
        set_window_activatable(
            self.hwnd,
            self.config.appearance.layer == DockLayer::Dynamic,
        );
    }

    pub(super) fn own_hwnds(&self) -> Vec<HWND> {
        let mut list = Vec::with_capacity(5);
        list.push(self.hwnd);
        if let Some(glass) = &self.glass {
            list.push(glass.hwnd());
        }
        if let Some(menu) = &self.menu {
            list.push(menu.hwnd());
        }
        if let Some(pool) = &self.menu_pool {
            list.push(pool.hwnd());
        }
        if let Some(tray_menu) = &self.tray_menu {
            list.push(tray_menu.hwnd);
        }
        list
    }

    pub(super) fn dock_rest_screen_rect(&self) -> WorkArea {
        let base = self.geometry.dock_base;
        let left = self.window_origin.0 + base.x.floor() as i32;
        let top = self.window_origin.1 + base.y.floor() as i32;
        WorkArea {
            left,
            top,
            right: left + base.width.ceil().max(1.0) as i32,
            bottom: top + base.height.ceil().max(1.0) as i32,
        }
    }

    pub(super) fn refresh_fullscreen_state(&mut self) {
        self.fullscreen_active =
            is_foreground_fullscreen_on(self.monitor.screen, &self.own_hwnds());
    }

    pub(super) fn sync_hotkeys(&mut self, notify_settings: bool) {
        if !self.persist || self.hotkeys_suspended {
            self.toggle_hotkey_reg = None;
            self.registered_toggle_hotkey = None;
            if self.hotkeys_suspended {
                self.toggle_hotkey_status = HotkeyStatusView {
                    active: false,
                    status: "录制快捷键中，全局热键已暂停".to_string(),
                };
            }
            if notify_settings {
                self.sync_hotkey_statuses();
            }
            return;
        }

        let toggle_cfg = self.config.behavior.toggle_hotkey.clone();
        if self.registered_toggle_hotkey.as_ref() != Some(&toggle_cfg)
            || (toggle_cfg.enabled && self.toggle_hotkey_reg.is_none())
        {
            self.toggle_hotkey_reg = None;
            self.registered_toggle_hotkey = Some(toggle_cfg.clone());
            self.toggle_hotkey_status = if !toggle_cfg.enabled {
                HotkeyStatusView {
                    active: false,
                    status: "已停用".to_string(),
                }
            } else {
                match HotkeyRegistration::register(self.hwnd, HOTKEY_TOGGLE_ID, &toggle_cfg) {
                    Ok(reg) => {
                        self.toggle_hotkey_reg = Some(reg);
                        HotkeyStatusView {
                            active: true,
                            status: format!("已生效：{}", toggle_cfg.format_label()),
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, hotkey = %toggle_cfg.format_label(), "toggle hotkey registration failed");
                        HotkeyStatusView {
                            active: false,
                            status: format!("注册失败：{error}"),
                        }
                    }
                }
            };
        }

        if notify_settings {
            self.sync_hotkey_statuses();
        }
    }

    fn quit(&self) {
        unsafe { PostQuitMessage(0) };
    }

    /// Saves state and stops timers. Safe to call more than once.
    pub fn shutdown(&mut self) {
        if !self.shutdown_done {
            self.save_now();
            self.shutdown_without_save();
        }
    }

    /// Stops timers without touching the user's configuration. Used by
    /// `--selftest`, which must be side-effect free.
    pub fn shutdown_without_save(&mut self) {
        if self.shutdown_done {
            return;
        }
        self.shutdown_done = true;
        self.running_scan = None;
        self.liquid_wallpaper = None;
        self.pending_mouse_move = None;
        self.presented_dock_bounds = None;
        self.kill_all_timers();
        self.toggle_hotkey_reg = None;
        self.presenter.detach();
        release_mouse();
        self.settings.shutdown();
        self.config_writer.shutdown();
        if let Some(mut tray) = self.tray.take() {
            tray.remove();
        }
        self.menu = None;
        self.menu_pool = None;
        self.tray_menu = None;
        self.glass = None;
        self.native_glass = false;
        self.glass_z_sync_queued = false;
        self.window_visible = false;
        set_window_visible(self.hwnd, false);
    }
}

pub(super) fn resolve_theme(mode: ThemeMode) -> ResolvedTheme {
    mode.resolve(prefers_light_theme())
}

pub(super) fn palette_for(config: &DockConfig, theme: ResolvedTheme) -> Palette {
    Palette::for_theme(theme).with_accent(config.appearance.accent)
}

pub(super) struct ConfigWriter {
    store: ConfigStore,
    state: Option<ConfigWriterState>,
}

struct ConfigWriterState {
    shared: Arc<(std::sync::Mutex<ConfigWriteSlot>, std::sync::Condvar)>,
    thread: std::thread::JoinHandle<()>,
}

struct ConfigWriteSlot {
    pending: Option<DockConfig>,
    writing: bool,
    stop: bool,
}

impl ConfigWriter {
    fn new(store: ConfigStore) -> Self {
        Self { store, state: None }
    }

    fn ensure_started(&mut self) -> Option<&ConfigWriterState> {
        if self.state.is_none() {
            let store = self.store.clone();
            let shared = Arc::new((
                std::sync::Mutex::new(ConfigWriteSlot {
                    pending: None,
                    writing: false,
                    stop: false,
                }),
                std::sync::Condvar::new(),
            ));
            let worker_shared = Arc::clone(&shared);
            match std::thread::Builder::new()
                .name("glide-dock-config-writer".to_string())
                .spawn(move || {
                    let (lock, cvar) = &*worker_shared;
                    loop {
                        let next = {
                            let mut slot = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            while slot.pending.is_none() && !slot.stop {
                                slot = cvar
                                    .wait(slot)
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                            }
                            if let Some(config) = slot.pending.take() {
                                slot.writing = true;
                                Some(config)
                            } else {
                                break;
                            }
                        };
                        if let Some(config) = next {
                            if let Err(error) = store.save(&config) {
                                tracing::error!(%error, "failed to save configuration");
                            }
                            let mut slot = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            slot.writing = false;
                            cvar.notify_all();
                        }
                    }
                }) {
                Ok(thread) => {
                    self.state = Some(ConfigWriterState { shared, thread });
                }
                Err(error) => {
                    tracing::warn!(%error, "config writer unavailable; saving synchronously");
                }
            }
        }
        self.state.as_ref()
    }

    pub(super) fn enqueue(&mut self, config: &DockConfig) {
        let Some(state) = self.ensure_started() else {
            if let Err(error) = self.store.save(config) {
                tracing::error!(%error, "failed to save configuration");
            }
            return;
        };
        let (lock, cvar) = &*state.shared;
        let mut slot = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.pending = Some(config.clone());
        cvar.notify_one();
    }

    /// A synchronous write supersedes a queued snapshot. Return whether there
    /// was an unsaved snapshot so a rejected import can restore that request.
    fn discard_pending_and_wait(&mut self) -> bool {
        let Some(state) = &self.state else {
            return false;
        };
        let (lock, cvar) = &*state.shared;
        let mut slot = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let discarded = slot.pending.take().is_some();
        while slot.writing {
            slot = cvar
                .wait(slot)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        discarded
    }

    pub(super) fn shutdown(&mut self) {
        let Some(state) = self.state.take() else {
            return;
        };
        {
            let (lock, cvar) = &*state.shared;
            let mut slot = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.stop = true;
            cvar.notify_all();
        }
        let _ = state.thread.join();
    }
}

impl Drop for ConfigWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(super) fn compute_empty_unresolved(config: &DockConfig) -> BTreeSet<u32> {
    config
        .items
        .iter()
        .filter(|item| {
            item.kind != ItemKind::Separator
                && item.kind != ItemKind::Widget
                && item.launch_type != LaunchType::PackagedApp
                && item.launch_type != LaunchType::ShellItem
                && item.target_path.trim().is_empty()
        })
        .map(|item| item.id)
        .collect()
}

pub(super) fn collect_existence_checks(config: &DockConfig) -> Vec<(u32, String)> {
    config
        .items
        .iter()
        .filter(|item| {
            item.kind != ItemKind::Separator
                && item.kind != ItemKind::Widget
                && item.launch_type != LaunchType::PackagedApp
                && item.launch_type != LaunchType::ShellItem
                && !item.target_path.trim().is_empty()
                && !is_remote_path(&item.target_path)
        })
        .map(|item| (item.id, item.target_path.clone()))
        .collect()
}

pub(super) fn icon_to_pixmap(image: IconImage) -> Option<Pixmap> {
    let size = IntSize::from_wh(image.width, image.height)?;
    Pixmap::from_vec(image.rgba, size)
}

pub(super) fn mouse_point(lparam: LPARAM) -> Point {
    let value = lparam.0 as u32;
    let x = (value & 0xFFFF) as u16 as i16 as i32;
    let y = ((value >> 16) & 0xFFFF) as u16 as i16 as i32;
    Point::new(x as f32, y as f32)
}

pub(super) fn screen_point(lparam: LPARAM) -> POINT {
    let value = lparam.0 as u32;
    POINT {
        x: (value & 0xFFFF) as u16 as i16 as i32,
        y: ((value >> 16) & 0xFFFF) as u16 as i16 as i32,
    }
}

pub(super) fn key_down(key: VIRTUAL_KEY) -> bool {
    let state = unsafe { GetAsyncKeyState(i32::from(key.0)) };
    (state as u16 & 0x8000) != 0
}

#[cfg(test)]
fn with_test_dock(count: u32, check: impl FnOnce(&mut DockApp)) {
    use dock_platform_windows::{create_layered_popup, register_class};
    use windows::Win32::Foundation::{LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, DestroyWindow};

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    let class = "GlideDock.HiddenTest";
    let instance = register_class(class, Some(wndproc)).unwrap();
    let hwnd = create_layered_popup(instance, class, "Test", 2, 2).unwrap();
    let store = ConfigStore::new(
        std::env::temp_dir().join(format!("dock-test-{}.json", std::process::id())),
    );
    let mut config = DockConfig::default();
    config.appearance.background_style = BackgroundStyle::Transparent;
    config.motion.respect_reduced_motion = false;
    config.items = (1..=count)
        .map(|id| dock_core::DockItem::widget(id, "Start", "start_menu"))
        .collect();
    let outcome = LoadOutcome {
        config,
        warnings: Vec::new(),
        backup: None,
        read_only: true,
        migrated: false,
    };
    let mut app = DockApp::new(hwnd, store, outcome, false, false).unwrap();
    app.window_origin = (-30_000, -30_000);
    check(&mut app);
    app.shutdown_without_save();
    unsafe {
        DestroyWindow(hwnd).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use dock_core::DockItem;
    use dock_platform_windows::paths_match;

    use super::items::insert_item_at;
    use super::render::{GLASS_RETRY_DELAYS_MS, glass_retry_delay};
    use super::tray_menu::{TRAY_RETRY_DELAYS_MS, tray_retry_delay};

    #[test]
    fn insert_item_at_respects_start_middle_and_end_positions() {
        let mut items = vec![
            DockItem::application(1, "A", r"C:\a.exe"),
            DockItem::application(2, "B", r"C:\b.exe"),
        ];
        assert_eq!(
            insert_item_at(&mut items, DockItem::separator(3), Some(1)),
            1
        );
        assert_eq!(
            insert_item_at(&mut items, DockItem::separator(4), Some(0)),
            0
        );
        assert_eq!(insert_item_at(&mut items, DockItem::separator(5), None), 4);
        assert_eq!(
            insert_item_at(&mut items, DockItem::separator(6), Some(99)),
            5
        );
        let ids: Vec<u32> = items.iter().map(|item| item.id).collect();
        assert_eq!(ids, vec![4, 1, 3, 2, 5, 6]);
    }

    #[test]
    fn tray_retries_are_bounded_to_one_minute() {
        assert_eq!(
            (0..TRAY_RETRY_DELAYS_MS.len())
                .map(|index| tray_retry_delay(index).expect("scheduled delay"))
                .sum::<u32>(),
            60_000
        );
        assert_eq!(tray_retry_delay(TRAY_RETRY_DELAYS_MS.len()), None);
    }

    #[test]
    fn glass_retries_are_bounded_to_thirty_seconds() {
        assert_eq!(
            (0..GLASS_RETRY_DELAYS_MS.len())
                .map(|index| glass_retry_delay(index).expect("scheduled delay"))
                .sum::<u32>(),
            30_000
        );
        assert_eq!(glass_retry_delay(GLASS_RETRY_DELAYS_MS.len()), None);
    }

    #[test]
    fn exact_paths_match_case_insensitively() {
        assert!(paths_match(r"C:\Tools\Editor.EXE", r"c:\tools\editor.exe"));
    }

    #[test]
    fn same_name_outside_windowsapps_does_not_match() {
        assert!(!paths_match(r"C:\Tools\python.exe", r"D:\Other\python.exe"));
    }

    #[test]
    fn packaged_alias_matches_windowsapps_executable() {
        assert!(paths_match(
            r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\notepad.exe",
            r"C:\Program Files\WindowsApps\Microsoft.WindowsNotepad_11.0\Notepad.exe"
        ));
        assert!(paths_match(
            r"C:\Tools\app.exe",
            r"C:\Program Files\WindowsApps\Vendor.App_1.0\App.exe"
        ));
    }
}
