//! Glide-Dock domain core: pure data, geometry and animation.
//!
//! This crate has **no OS dependencies**: it never touches the filesystem, the
//! registry or the Win32 API. That makes layout and animation deterministic and
//! unit-testable.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod animation;
pub mod announcements;
pub mod config_export;
pub mod events;
pub mod fonts;
pub mod geometry;
pub mod icon_packs;
pub mod layout;
pub mod liquid_glass;
pub mod magnification;
pub mod models;
pub mod motion;
pub mod settings_ipc;
pub mod state;
pub mod sync;
pub mod theme;

pub use animation::{ScalarSpring, Spring, StepOutcome};
pub use announcements::{
    ANNOUNCEMENT_SCHEMA_VERSION, Announcement, AnnouncementAction, AnnouncementAppAction,
    AnnouncementCategory, AnnouncementContext, AnnouncementFeed, AnnouncementLevel,
    AnnouncementSurface, AnnouncementTarget, DistributionChannel, MAX_ANNOUNCEMENTS,
    MAX_ANNOUNCEMENTS_BYTES, filter_and_sort_announcements, is_allowed_announcement_url,
    is_safe_web_path, is_valid_announcement_id, markdown_to_plain_text, normalize_feed,
    parse_rfc3339_utc, parse_semver_core, select_popup_announcement,
};
pub use config_export::{ConfigExport, ConfigExportKind, ConfigExportRef, EXPORT_FORMAT};
pub use events::DockCommand;
pub use fonts::{
    CloudFontCatalog, DEFAULT_BUNDLED_FONT_ID, FOLLOW_ZH_FONT_ID, FontCatalogEntry, FontLanguage,
    InstalledFontSidecar, SYSTEM_FONT_ID, format_byte_size, normalize_en_font_id,
    normalize_font_id,
};
pub use geometry::{Point, Rect, Size};
pub use icon_packs::{
    CloudIconPackCatalog, CustomIconRef, IconOrigin, IconPackIndex, IconPackManifest,
    IconPackMapping, IconPackSource, SUPPORTED_ICON_IMAGE_EXTENSIONS, is_safe_custom_icon_filename,
    is_safe_icon_pack_id, is_safe_pack_rel_path, is_supported_icon_image_extension,
    normalize_icon_pack_id, sanitize_icon_pack_id,
};
pub use layout::{
    DockGeometry, FrameLayout, LayoutMode, MAX_FRAME_EDGE, MAX_FRAME_PIXELS, Metrics,
    drag_preview_slot_centers, frame_allocatable, insertion_index, insertion_index_excluding,
    snapped_dock_bounds, tooltip_rect,
};
pub use models::{
    Appearance, AutoHideMode, BackgroundStyle, Behavior, CONFIG_VERSION, DockConfig, DockFont,
    DockItem, DockLayer, DockPosition, HotkeyBinding, HotkeyModifiers, HoverPreset, ItemKind,
    LaunchPreset, LaunchType, MAX_HOVER_SCALE, MonitorConfig, MotionConfig, RECYCLE_BIN_TARGET,
    canonical_shell_target, infer_launch_type, is_recycle_bin_target, is_shell_item_target,
};
pub use motion::{
    IconMotion, MotionEngine, MotionSnapshot, MotionTuning, RippleMotion, waiting_opacity,
};
pub use settings_ipc::{HotkeyStatusView, ReleaseRouteMode, StartupChoice};
pub use state::{
    DockState, DragSession, MenuAction, MenuEntry, MenuIcon, MenuTarget, TooltipState,
};
pub use sync::LockRecover;
pub use theme::{AccentColor, Color, Palette, ResolvedTheme, ThemeMode};
