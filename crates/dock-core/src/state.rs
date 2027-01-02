//! Runtime state shared by the application layer and the renderer.

use std::collections::BTreeSet;

use crate::geometry::Point;
use crate::models::{BackgroundStyle, RenderMode};

/// The context menu target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    /// A specific dock item.
    Item(u32),
    /// The dock background.
    Background,
}

/// Icons drawn next to context menu entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuIcon {
    /// Launch / open.
    Open,
    /// Show in Explorer.
    Folder,
    /// Remove from the dock.
    Trash,
    /// Settings.
    Settings,
    /// Quit the application.
    Power,
    /// Appearance / theme.
    Appearance,
    /// Background material style.
    Backdrop,
    /// Dock layer.
    Layers,
    /// Check mark for a selected option.
    Check,
    /// No glyph, used to keep option columns aligned.
    Blank,
    /// Start menu display.
    Start,
    /// Visual separator insertion.
    Separator,
    /// Packaged / Store application grid.
    StoreApp,
    /// Padlock / lock layout indicator.
    Lock,
    /// UAC elevation shield.
    Shield,
    /// Launch a fresh window instance.
    NewWindow,
    /// Custom image / icon picker.
    Image,
    /// Reset icon override back to default.
    Reset,
}

/// Action attached to a context menu entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    /// No action; used by submenu rows.
    Noop,
    /// Launch or focus the item.
    Activate(u32),
    /// Always spawn a new window/instance for an item.
    LaunchNewWindow(u32),
    /// Launch an executable or shortcut elevated (`runas`).
    RunAsAdmin(u32),
    /// Reveal the item in Explorer.
    OpenLocation(u32),
    /// Pick a custom icon image for the item.
    CustomizeIcon(u32),
    /// Clear the item's custom icon override.
    ResetIcon(u32),
    /// Remove the item from the dock.
    Remove(u32),
    /// Open the settings window.
    OpenSettings,
    /// Add the built-in Windows Start menu widget.
    AddStartWidget,
    /// Add a visual separator.
    AddSeparator,
    /// Scan installed Store / packaged apps and add one.
    AddStoreApp,
    /// Offer built-in shell namespace folders (This PC, Recycle Bin) and add one.
    AddSystemItem,
    /// Empty the Recycle Bin (shell shows its own confirmation).
    EmptyRecycleBin,
    /// Quit Glide-Dock.
    Quit,
    /// Follow the Windows app theme.
    ThemeSystem,
    /// Force the light theme.
    ThemeLight,
    /// Force the dark theme.
    ThemeDark,
    /// Select the dock background material style.
    Background(BackgroundStyle),
    /// Select automatic scheduling or force a renderer.
    Render(RenderMode),
    /// Select an absolute index in the current asynchronous add-item result.
    Pick(usize),
    /// Scroll a page in the current add-item menu.
    PickerPage(i8),
    /// Keep the dock above the desktop.
    LayerDesktop,
    /// Raise the dock while interacting.
    LayerDynamic,
    /// Keep the dock above normal windows.
    LayerTopmost,
}

/// One context menu entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    /// A clickable entry.
    Action {
        /// Visible label.
        label: String,
        /// Action performed on click.
        action: MenuAction,
        /// Glyph drawn on the left.
        icon: MenuIcon,
        /// Destructive entries use the danger color.
        danger: bool,
        /// Draw a submenu chevron instead of activating directly.
        chevron: bool,
        /// Draw a check mark in the icon column.
        checked: bool,
        /// Render muted and reject clicks.
        disabled: bool,
    },
    /// A thin separator line.
    Separator,
}

impl MenuEntry {
    /// One validation path for keyboard, pointer and tray commands.
    #[must_use]
    pub fn command(&self) -> Option<MenuAction> {
        match self {
            Self::Action {
                action,
                disabled: false,
                ..
            } => Some(*action),
            _ => None,
        }
    }

    /// Moves between selectable rows with wraparound, skipping separators and disabled actions.
    #[must_use]
    pub fn next_row(entries: &[Self], from: Option<usize>, forward: bool) -> Option<usize> {
        let len = entries.len();
        let mut index =
            from.filter(|&i| i < len)
                .unwrap_or(if forward { len.saturating_sub(1) } else { 0 });
        for _ in 0..len {
            index = if forward {
                (index + 1) % len
            } else {
                (index + len - 1) % len
            };
            if entries[index].command().is_some() {
                return Some(index);
            }
        }
        None
    }
    /// Creates a regular entry.
    #[must_use]
    pub fn action(label: impl Into<String>, action: MenuAction, icon: MenuIcon) -> Self {
        Self::Action {
            label: label.into(),
            action,
            icon,
            danger: false,
            chevron: false,
            checked: false,
            disabled: false,
        }
    }

    /// Creates a disabled informational entry.
    #[must_use]
    pub fn disabled(label: impl Into<String>, icon: MenuIcon) -> Self {
        Self::Action {
            label: label.into(),
            action: MenuAction::Noop,
            icon,
            danger: false,
            chevron: false,
            checked: false,
            disabled: true,
        }
    }

    /// Creates a destructive entry.
    #[must_use]
    pub fn danger(label: impl Into<String>, action: MenuAction, icon: MenuIcon) -> Self {
        Self::Action {
            label: label.into(),
            action,
            icon,
            danger: true,
            chevron: false,
            checked: false,
            disabled: false,
        }
    }

    /// Creates a submenu row; the app attaches the child entries.
    #[must_use]
    pub fn submenu(label: impl Into<String>, icon: MenuIcon) -> Self {
        Self::Action {
            label: label.into(),
            action: MenuAction::Noop,
            icon,
            danger: false,
            chevron: true,
            checked: false,
            disabled: false,
        }
    }

    /// Creates a checkable option; unchecked options keep an empty icon column.
    #[must_use]
    pub fn option(label: impl Into<String>, action: MenuAction, checked: bool) -> Self {
        Self::Action {
            label: label.into(),
            action,
            icon: if checked {
                MenuIcon::Check
            } else {
                MenuIcon::Blank
            },
            danger: false,
            chevron: false,
            checked,
            disabled: false,
        }
    }
}

/// A drag session in progress.
#[derive(Debug, Clone, PartialEq)]
pub struct DragSession {
    /// Id of the dragged item.
    pub item_id: u32,
    /// Original index of the dragged item.
    pub from: usize,
    /// Cursor offset from the icon's left edge when the drag started.
    pub grab_dx: f32,
    /// Where the pointer went down (for the threshold test).
    pub origin: Point,
    /// Current pointer position in window-local coordinates.
    pub cursor: Point,
    /// Current insertion index in the *remaining* item list.
    pub insertion: usize,
    /// Whether the 8 DIP threshold has been crossed.
    pub active: bool,
    /// Whether the pointer is in the drag-above-dock removal zone.
    pub removing: bool,
}

/// Active tooltip target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TooltipState {
    /// Item index currently described.
    pub index: Option<usize>,
}

/// Everything that changes while the dock is running.
#[derive(Debug, Clone, Default)]
pub struct DockState {
    /// Cursor position in window-local pixel coordinates, `None` when the
    /// pointer is not over the dock.
    pub cursor: Option<Point>,
    /// Index of the hovered item.
    pub hovered: Option<usize>,
    /// Id of the item pressed but not yet released.
    pub pressed: Option<u32>,
    /// Active drag session.
    pub drag: Option<DragSession>,
    /// Ids of items whose process is running.
    pub running: BTreeSet<u32>,
    /// Ids of items whose target path no longer resolves.
    pub unresolved: BTreeSet<u32>,
    /// Hover tooltip state.
    pub tooltip: TooltipState,
    /// True while the context menu is open.
    pub menu_open: bool,
    /// Item index selected by keyboard navigation.
    pub keyboard_selected: Option<usize>,
    /// True while the dock window owns foreground focus for keyboard navigation.
    pub keyboard_focused: bool,
    /// Live Recycle Bin item count, when a bin entry is pinned and has been
    /// queried. Runtime only: never persisted, so exports stay clean.
    pub recycle_bin_count: Option<u64>,
}

impl DockState {
    /// Returns `true` when the given item is running.
    #[must_use]
    pub fn is_running(&self, id: u32) -> bool {
        self.running.contains(&id)
    }

    /// Returns `true` when the given item is unresolved.
    #[must_use]
    pub fn is_unresolved(&self, id: u32) -> bool {
        self.unresolved.contains(&id)
    }

    /// Clears transient pointer state (used when the window loses the pointer).
    pub fn clear_pointer(&mut self) {
        self.cursor = None;
        self.hovered = None;
        self.pressed = None;
        self.tooltip.index = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_navigation_wraps_and_skips_inactive_rows() {
        let entries = [
            MenuEntry::Separator,
            MenuEntry::submenu("渲染模式", MenuIcon::Settings),
            MenuEntry::disabled("锁定", MenuIcon::Lock),
            MenuEntry::option("自动", MenuAction::Render(RenderMode::Auto), true),
        ];
        assert_eq!(MenuEntry::next_row(&entries, None, true), Some(1));
        assert_eq!(MenuEntry::next_row(&entries, Some(1), false), Some(3));
        assert_eq!(MenuEntry::next_row(&entries, Some(3), true), Some(1));
        assert_eq!(MenuEntry::next_row(&entries[2..3], None, false), None);
        assert_eq!(MenuEntry::next_row(&[], None, true), None);
    }

    #[test]
    fn running_and_unresolved_are_independent() {
        let mut state = DockState::default();
        state.running.insert(1);
        state.unresolved.insert(2);
        assert!(state.is_running(1));
        assert!(!state.is_unresolved(1));
        assert!(state.is_unresolved(2));
    }

    #[test]
    fn clear_pointer_resets_transient_fields() {
        let mut state = DockState {
            cursor: Some(Point::new(1.0, 2.0)),
            hovered: Some(3),
            pressed: Some(4),
            tooltip: TooltipState { index: Some(3) },
            ..DockState::default()
        };
        state.clear_pointer();
        assert!(state.cursor.is_none());
        assert!(state.hovered.is_none());
        assert!(state.pressed.is_none());
        assert!(state.tooltip.index.is_none());
    }
}
