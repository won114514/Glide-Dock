//! Shared popup navigation and bounded add-item menus.

use dock_core::state::{MenuAction, MenuEntry, MenuIcon};
use dock_platform_windows::{
    ResolvedEntry, foreground_window, restore_foreground_window, set_window_activatable,
};
use dock_render::MenuLayout;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;

/// Remember which window actually received focus. If Windows denies foreground
/// activation, keep pointer navigation working without attaching input queues.
#[derive(Default)]
pub(in crate::app) struct PopupFocus {
    previous: Option<HWND>,
    expected: Option<HWND>,
}

impl PopupFocus {
    pub(in crate::app) fn acquire(hwnd: HWND, activate: bool) -> Self {
        let previous = foreground_window();
        if activate {
            set_window_activatable(hwnd, true);
            unsafe {
                let _ = SetForegroundWindow(hwnd);
            }
        }
        Self {
            previous,
            expected: foreground_window(),
        }
    }

    pub(in crate::app) fn lost(&self) -> bool {
        self.expected
            .is_some_and(|expected| foreground_window().is_some_and(|fg| fg != expected))
    }

    pub(in crate::app) fn restore(&mut self, hwnd: HWND) {
        if let Some(previous) = self.previous.take()
            && previous != hwnd
            && foreground_window() == Some(hwnd)
        {
            restore_foreground_window(previous);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum MenuKey {
    Step(bool),
    Edge(bool),
    Page(bool),
    Open,
    Back,
    Activate,
    Close,
}

impl MenuKey {
    /// Only navigation keys repeat. Holding Enter while the picker loads
    /// must not also activate its first result.
    pub(in crate::app) fn accept_keydown(wparam: WPARAM, lparam: LPARAM) -> bool {
        let repeated = lparam.0 & (1 << 30) != 0;
        !repeated
            || matches!(
                Self::parse(wparam.0 as u16),
                Some(Self::Step(_) | Self::Page(_))
            )
    }
    pub(in crate::app) fn parse(key: u16) -> Option<Self> {
        Some(match VIRTUAL_KEY(key) {
            VK_DOWN => Self::Step(true),
            VK_UP => Self::Step(false),
            VK_HOME => Self::Edge(true),
            VK_END => Self::Edge(false),
            VK_NEXT => Self::Page(true),
            VK_PRIOR => Self::Page(false),
            VK_RIGHT => Self::Open,
            VK_LEFT => Self::Back,
            VK_RETURN | VK_SPACE => Self::Activate,
            VK_ESCAPE => Self::Close,
            _ => return None,
        })
    }

    pub(in crate::app) fn navigate(
        self,
        entries: &[MenuEntry],
        current: Option<usize>,
    ) -> Option<usize> {
        match self {
            Self::Step(forward) => MenuEntry::next_row(entries, current, forward),
            Self::Edge(first) => MenuEntry::next_row(entries, None, first),
            Self::Page(forward) => MenuEntry::next_row(entries, None, !forward),
            _ => current,
        }
    }
}

/// Keep one fixed-size surface and rebuild only the visible page. Absolute
/// indices keep duplicate display names distinct and preserve scan order.
pub(in crate::app) struct MenuPicker {
    entries: Vec<ResolvedEntry>,
    icon: MenuIcon,
    page: usize,
    pages: usize,
    capacity: usize,
    wheel_remainder: i32,
}

impl MenuPicker {
    pub(in crate::app) fn new(
        entries: Vec<ResolvedEntry>,
        icon: MenuIcon,
        probe: &MenuLayout,
        work_height: f32,
    ) -> Self {
        // The probe contains a title and a separator. Leave room for both
        // paging buttons and the same 8 DIP edges used by place_menu_bubble.
        let available = work_height - 16.0 * probe.scale - probe.bubble.height;
        let rows = (available / probe.rows[0].rect.height).floor() as usize;
        let capacity = if entries.len() <= rows.min(16) {
            entries.len()
        } else {
            rows.saturating_sub(2).clamp(1, 16)
        };
        // Distribute entries across pages evenly. Keeping the last page
        // within one row of the first avoids a nearly empty tall popup.
        let pages = entries.len().div_ceil(capacity.max(1)).max(1);
        let capacity = entries.len().div_ceil(pages);
        Self {
            entries,
            icon,
            page: 0,
            pages,
            capacity,
            wheel_remainder: 0,
        }
    }

    fn range(&self) -> std::ops::Range<usize> {
        let boundary = |page: usize| (self.entries.len() * page).div_ceil(self.pages);
        boundary(self.page)..boundary(self.page + 1)
    }

    pub(in crate::app) fn sizing_rows(&self) -> Vec<MenuEntry> {
        let mut rows = self.rows();
        if self.pages > 1 {
            // Include a representative long name from the full list without
            // shaping text for thousands of off-screen entries.
            if let Some(longest) = self.entries.iter().max_by_key(|e| e.display_name.len()) {
                rows[2] = MenuEntry::action(&longest.display_name, MenuAction::Noop, self.icon);
            }
            let count = self.entries.len();
            rows[0] = MenuEntry::disabled(
                format!("添加商店应用    {count}–{count} / {count}"),
                self.icon,
            );
        }
        rows
    }

    pub(in crate::app) fn get(&self, index: usize) -> Option<&ResolvedEntry> {
        self.entries.get(index)
    }

    pub(in crate::app) fn rows(&self) -> Vec<MenuEntry> {
        let total = self.entries.len();
        let title = if self.icon == MenuIcon::StoreApp {
            "添加商店应用"
        } else {
            "添加系统项"
        };
        let paged = total > self.capacity;
        let std::ops::Range { start, end } = self.range();
        let mut rows = Vec::with_capacity(self.capacity + 4);
        rows.push(MenuEntry::disabled(
            format!("{title}    {}–{end} / {total}", start + 1),
            self.icon,
        ));
        rows.push(MenuEntry::Separator);
        for i in start..start + self.capacity {
            rows.push(match self.entries.get(i).filter(|_| i < end) {
                Some(item) => MenuEntry::action(&item.display_name, MenuAction::Pick(i), self.icon),
                None => MenuEntry::disabled("", MenuIcon::Blank),
            });
        }
        if paged {
            for (label, delta, enabled) in [
                ("上一页    PgUp", -1, start > 0),
                ("下一页    PgDn", 1, end < total),
            ] {
                rows.push(if enabled {
                    MenuEntry::action(label, MenuAction::PickerPage(delta), MenuIcon::Blank)
                } else {
                    MenuEntry::disabled(label, MenuIcon::Blank)
                });
            }
        }
        rows
    }

    pub(in crate::app) fn wheel(&mut self, delta: i16) -> isize {
        self.wheel_remainder += i32::from(delta);
        let pages = self.wheel_remainder / 120;
        self.wheel_remainder %= 120;
        -pages as isize
    }

    pub(in crate::app) fn turn(&mut self, pages: isize) -> bool {
        let old = self.page;
        self.page = self.page.saturating_add_signed(pages).min(self.pages - 1);
        old != self.page
    }

    /// Emulate the native picker's first-letter cycling across the full list.
    pub(in crate::app) fn find_initial(
        &mut self,
        ch: char,
        current: Option<usize>,
    ) -> Option<(usize, bool)> {
        if ch.is_control() || ch.is_whitespace() {
            return None;
        }
        let total = self.entries.len();
        let start = current.map_or(self.range().start, |index| index + 1);
        let index = (0..total)
            .map(|offset| (start + offset) % total)
            .find(|&index| {
                self.entries[index]
                    .display_name
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(|first| first.to_lowercase().eq(ch.to_lowercase()))
            })?;
        let previous = self.page;
        self.page = index * self.pages / total;
        Some((2 + index - self.range().start, self.page != previous))
    }

    /// Returns the row to highlight and whether the backing page changed.
    pub(in crate::app) fn navigate(
        &mut self,
        key: MenuKey,
        current: Option<usize>,
    ) -> (usize, bool) {
        let total = self.entries.len();
        let last = total.saturating_sub(1);
        let range = self.range();
        let previous = self.page;
        let index = match key {
            MenuKey::Edge(first) => {
                if first {
                    0
                } else {
                    last
                }
            }
            MenuKey::Page(next) => {
                let offset = current.unwrap_or(range.start).saturating_sub(range.start);
                self.turn(if next { 1 } else { -1 });
                let dest = self.range();
                (dest.start + offset).min(dest.end.saturating_sub(1))
            }
            MenuKey::Step(true) => {
                current.map_or(range.start, |i| if i == last { 0 } else { i + 1 })
            }
            MenuKey::Step(false) => current.map_or(range.end.saturating_sub(1), |i| {
                i.checked_sub(1).unwrap_or(last)
            }),
            _ => range.start,
        };
        self.page = index * self.pages / total.max(1);
        (2 + index - self.range().start, self.page != previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker(total: usize, scale: f32, height: f32) -> MenuPicker {
        let entries = (0..total)
            .map(|i| ResolvedEntry::packaged_app(format!("App {i}"), format!("Pkg_{i}!App")))
            .collect();
        let probe = dock_render::menu_layout(
            &dock_render::NoText,
            &[
                MenuEntry::disabled("", MenuIcon::StoreApp),
                MenuEntry::Separator,
            ],
            scale,
        );
        MenuPicker::new(entries, MenuIcon::StoreApp, &probe, height)
    }

    #[test]
    fn repeated_enter_does_not_activate_new_results_and_initials_cycle_across_pages() {
        assert!(!MenuKey::accept_keydown(
            WPARAM(usize::from(VK_RETURN.0)),
            LPARAM(1 << 30)
        ));
        assert!(MenuKey::accept_keydown(
            WPARAM(usize::from(VK_DOWN.0)),
            LPARAM(1 << 30)
        ));
        let mut picker = picker(257, 2.0, 720.0);
        picker.entries[204].display_name = "Zoom".to_owned();
        picker.entries[218].display_name = "Zulu".to_owned();
        for (current, next) in [(None, 204), (Some(204), 218), (Some(218), 204)] {
            let (row, _) = picker.find_initial('z', current).unwrap();
            assert_eq!(picker.rows()[row].command(), Some(MenuAction::Pick(next)));
        }
        assert!(picker.find_initial(' ', None).is_none());
    }

    #[test]
    fn picker_pages_fit_work_area_and_expose_every_item_exactly_once() {
        for (scale, height) in [(1.0, 720.0), (1.5, 820.0), (2.0, 600.0), (3.0, 900.0)] {
            let mut picker = picker(193, scale, height);
            let mut seen = vec![];
            let mut row_count = None;
            loop {
                let rows = picker.rows();
                let layout = dock_render::menu_layout(&dock_render::NoText, &rows, scale);
                assert!(layout.bubble.height + 16.0 * scale <= height);
                assert_eq!(rows.len(), *row_count.get_or_insert(rows.len()));
                let blank = rows
                    .iter()
                    .filter(|e| matches!(e, MenuEntry::Action{ label, .. } if label.is_empty()))
                    .count();
                assert!(blank <= 1);
                for entry in rows {
                    if let Some(MenuAction::Pick(index)) = entry.command() {
                        seen.push(index);
                    }
                }
                if !picker.turn(1) {
                    break;
                }
            }
            assert_eq!(seen, (0..193).collect::<Vec<_>>());
            assert!(picker.rows().last().unwrap().command().is_none());
            assert!(picker.turn(-1));
        }
    }

    #[test]
    fn picker_keyboard_and_precision_wheel_cross_page_boundaries() {
        let mut picker = picker(103, 1.5, 800.0);
        assert_eq!(picker.wheel(-60), 0);
        assert_eq!(picker.wheel(-60), 1);
        assert_eq!(picker.wheel(240), -2);
        let first_page_end = picker.capacity - 1;
        for (key, current, expected) in [
            (
                MenuKey::Step(true),
                Some(first_page_end),
                first_page_end + 1,
            ),
            (
                MenuKey::Step(false),
                Some(first_page_end + 1),
                first_page_end,
            ),
            (MenuKey::Edge(false), None, 102),
            (MenuKey::Step(true), Some(102), 0),
            (MenuKey::Step(false), Some(0), 102),
            (MenuKey::Edge(true), None, 0),
            (MenuKey::Page(true), Some(0), picker.capacity),
        ] {
            let (row, _) = picker.navigate(key, current);
            assert_eq!(
                picker.rows()[row].command(),
                Some(MenuAction::Pick(expected))
            );
        }
    }
}
