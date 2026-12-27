//! Glide-Dock's Windows platform layer.
//!
//! This crate is the only place that talks to Win32 / COM. It knows nothing
//! about configuration files or the renderer.

#![warn(missing_docs)]

pub mod announcements;
pub mod com;
pub mod device;
pub mod dragdrop;
pub mod error;
pub mod file_dialog;
pub mod font_release;
pub mod fonts;
pub mod glass;
pub mod http;
pub mod icon_cache;
pub mod icon_packs;
pub mod icons;
pub mod monitor;
#[cfg(any(debug_assertions, feature = "preview"))]
pub mod preview;
pub mod process;
pub mod recycle;
pub mod registry;
pub mod release;
pub mod resolver;
pub mod shell;
pub mod snap_backdrop;
pub mod startup;
mod startup_store;
pub mod store;
pub mod surface;
pub mod system;
pub mod system_items;
pub mod text;
pub mod tracker;
pub mod tray;
pub mod wallpaper;
pub mod window;
pub mod winrt;

pub use announcements::{RemoteAnnouncementFeed, fetch_remote_announcements};
pub use com::ComGuard;
pub use device::{DeviceProfile, DisplaySnapshot, collect_device_profile};
pub use dragdrop::{DropPayload, accept_files, parse_drop};
pub use error::{PlatformError, Result};
pub use file_dialog::{
    pick_custom_icon_file, pick_files, pick_folder, pick_icon_pack_zip, pick_open_path,
    pick_save_path,
};
pub use fonts::{
    CachedCloudFontCatalog, find_catalog_entry, find_font_by_id, font_catalog_cache_path,
    font_download_cache_dir, fonts_dir_writable, fonts_root, load_cached_cloud_catalog,
    load_font_catalog, parse_cloud_font_catalog, pick_local_font_files, resolve_font_files,
    resolve_font_files_from, save_cached_cloud_catalog,
};
pub use glass::{GlassBackdrop, GlassSpec, WM_APP_GLASS_Z_DRIFT, clear_glass_z_drift_pending};
pub use icon_cache::IconCache;
pub use icon_packs::{
    InstalledIconPack, collect_referenced_custom_icons, delete_icon_pack, import_custom_icon_file,
    import_icon_pack_from_folder, import_icon_pack_from_zip, list_pack_icon_entries,
    remove_unreferenced_custom_icon, resolve_custom_icon_path, scan_installed_icon_packs,
};
pub use icons::{
    IconImage, IconResult, IconService, WM_ICON_READY, decode_image_file, extract_icon,
    extract_icon_thumbnail, resize_icon_to_fit,
};
pub use monitor::{
    MenuPlacement, MonitorMetrics, VsyncPacer, WorkArea, metrics_for_point, metrics_for_window,
    place_dock, place_menu_bubble, primary_work_area,
};
#[cfg(any(debug_assertions, feature = "preview"))]
pub use preview::{
    DecodedImage, LivePreviewStage, ShortcutCandidate, StageArrangeSpec, StageGlassSpec,
    StageMenuOverlay, enumerate_shortcut_candidates, load_image_cover, load_theme_wallpaper,
    system_wallpaper_path, theme_wallpaper_candidates,
};
pub use recycle::{
    RecycleAction, RecycleBinState, RecycleJob, RecycleReport, RecycleService,
    WM_APP_RECYCLE_RESULT, empty_recycle_bin, query_recycle_bin, send_to_recycle_bin,
};
pub use resolver::{ResolveResult, ResolveService, WM_PATHS_RESOLVED};
pub use shell::{
    ResolvedEntry, expand_environment, is_remote_path, launch, launch_as_admin, open_path,
    open_start_menu, resolve, reveal,
};
pub use store::{StoreApp, StoreAppService, WM_APP_STORE_APPS, pick_store_app, scan_store_apps};
pub use surface::LayeredSurface;
#[cfg(feature = "store")]
pub use system::desktop_starting;
pub use system::{
    DesktopReadinessReport, GUARD_STOP_EVENT, RunningWindowAction, SETUP_OPERATION_MUTEX,
    SingleInstance, SingleInstanceOutcome, VisibleWindowIndex, animations_enabled,
    focus_or_toggle_running_app, has_visible_window, has_window_overlapping_rect,
    is_admin_approval_mode_enabled, is_builtin_admin_without_approval, is_builtin_administrator,
    is_dock_occluded, is_elevated, is_foreground_fullscreen_on, is_low_integrity,
    memory_load_percent, paths_match, prefers_light_theme, secure_random_hex, show_message,
    trim_working_set, visible_window_paths, wait_for_desktop, wait_for_desktop_report,
    windows_build,
};
pub use system_items::{
    SystemItem, SystemItemService, WM_APP_SYSTEM_ITEMS, known_system_items, pick_system_item,
};
pub use text::{
    LocalFontMetadata, TextBitmap, TextRenderer, TextWeight, centered_baseline, inspect_font_file,
};
pub use tracker::{
    WM_APP_DISPLAY_STATE, WM_APP_FOREGROUND_CHANGED, WM_APP_LAUNCH_RESULT, WM_APP_MOVE_SIZE,
    WM_APP_SNAP_PREVIEW, WM_APP_WINDOW_EVENT, WindowTracker, clear_display_event_pending,
    clear_window_event_pending, take_pending_foreground_hwnd,
};
pub use tray::{TrayEvent, TrayIcon, WM_APP_TRAY};
pub use wallpaper::{
    WM_APP_WALLPAPER_READY, WallpaperPosition, WallpaperRequest, WallpaperResult, WallpaperService,
    has_dynamic_wallpaper_on,
};
pub use window::{
    DockZPlacement, HotkeyKeyboardSample, HotkeyRegistration, StackPlacementResult, StackSnapshot,
    apply_dwm_window_chrome, capture_mouse, clear_window_region, copydata_payload,
    create_layered_popup, create_message_window, cursor_position, focus_dock_window,
    foreground_window, hide_dock_and_glass, inspect_dock_stack, is_desktop_or_taskbar_window,
    is_glass_above_dock, is_glass_immediately_below, is_window, is_window_iconic,
    is_window_in_move_size, is_window_topmost, is_window_visible, last_error, move_dock_and_glass,
    place_dock_stack, raise_topmost, register_class, release_mouse, restore_foreground_window,
    sample_hotkey_keyboard, screen_to_client, send_copydata_from, set_bounds, set_dwm_border_color,
    set_rounded_window_region, set_window_activatable, set_window_input_region, set_window_visible,
    wide, window_class_name, window_process_id,
};

/// Window class name for the dock window.
pub const DOCK_WINDOW_CLASS: &str = "Glide-Dock.DockWindow";

/// Window class name for the context menu window.
pub const MENU_WINDOW_CLASS: &str = "Glide-Dock.MenuWindow";

#[cfg(test)]
pub(crate) fn test_data_dir() -> std::path::PathBuf {
    // Keep test files inside the workspace so restrictive build sandboxes
    // (which deny writes to %TEMP%) can still run the suite.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root exists")
        .join("target")
        .join("test-data");
    let _ = std::fs::create_dir_all(&dir);
    dir
}
