//! Glide-Dock domain core: pure data, geometry and animation.
//!
//! This crate has **no OS dependencies**: it never touches the filesystem, the
//! registry or the Win32 API. That makes layout and animation deterministic and
//! unit-testable.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod animation;
pub mod config_export;
pub mod events;
pub mod fonts;
pub mod geometry;
pub mod layout;
pub mod magnification;
pub mod models;
pub mod motion;
pub mod settings_ipc;
pub mod state;
pub mod sync;
pub mod theme;

pub use animation::{ScalarSpring, Spring, StepOutcome};
pub use config_export::{ConfigExport, ConfigExportKind, EXPORT_FORMAT};
pub use events::DockCommand;
pub use fonts::{
    CloudFontCatalog, DEFAULT_BUNDLED_FONT_ID, FOLLOW_ZH_FONT_ID, FontCatalogEntry, FontLanguage,
    InstalledFontSidecar, SYSTEM_FONT_ID, format_byte_size, normalize_en_font_id,
    normalize_font_id,
};
pub use geometry::{Point, Rect, Size};
pub use layout::{
    DockGeometry, FrameLayout, MAX_FRAME_EDGE, MAX_FRAME_PIXELS, Metrics,
    drag_preview_slot_centers, frame_allocatable, insertion_index, insertion_index_excluding,
    insertion_x_excluding, tooltip_rect,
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
    DockState, DragSession, ErrorToast, MenuAction, MenuEntry, MenuIcon, MenuTarget, TooltipState,
};
pub use sync::LockRecover;
pub use theme::{AccentColor, Color, Palette, ResolvedTheme, ThemeMode};
