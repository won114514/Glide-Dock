//! Notification-area icon retry logic and multi-level tray popup menu.

use dock_core::geometry::Point;
use dock_core::models::{BackgroundStyle, DockLayer, RenderMode};
use dock_core::state::{MenuAction, MenuEntry, MenuIcon};
use dock_core::theme::ThemeMode;
use dock_platform_windows::{
    LayeredSurface, TrayEvent, TrayIcon, create_layered_popup, cursor_position, metrics_for_point,
    place_menu_bubble, register_class,
};
use dock_render::MenuLayout;
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_TOPMOST, KillTimer,
    MA_NOACTIVATE, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_TIMER,
};

use super::input::{MenuKey, PopupFocus};
use super::menu::fit_menu_layout;
use super::{DockApp, TIMER_TRAY_RETRY, key_down, mouse_point};
use crate::wndproc::dock_wndproc;

const TRAY_MENU_CLASS: &str = "Glide-Dock.TrayMenu";
const TIMER_TRAY_MENU: usize = 7;
const TRAY_MENU_POLL_MS: u32 = 40;
pub(super) const TRAY_RETRY_DELAYS_MS: [u32; 6] = [1_000, 2_000, 4_000, 8_000, 16_000, 29_000];

pub(super) fn tray_retry_delay(index: usize) -> Option<u32> {
    TRAY_RETRY_DELAYS_MS.get(index).copied()
}

pub(super) struct TraySubmenuView {
    parent: usize,
    frame: Option<dock_render::MenuCanvas>,
    entries: Vec<MenuEntry>,
    layout: MenuLayout,
    screen_position: Point,
}

pub(super) struct TrayMenuView {
    pub(super) hwnd: HWND,
    focus: PopupFocus,
    keyboard_cursor: Option<POINT>,
    surface: LayeredSurface,
    origin: Point,
    width: u32,
    height: u32,
    canvas: Option<Pixmap>,
    root_frame: Option<dock_render::MenuCanvas>,
    entries: Vec<MenuEntry>,
    layout: MenuLayout,
    screen_position: Point,
    child: Option<TraySubmenuView>,
    hovered: Option<usize>,
    child_hovered: Option<usize>,
    pub(super) visible: bool,
}

impl TrayMenuView {
    fn create(owner: HWND) -> Result<Self, Box<dyn std::error::Error>> {
        let instance = register_class(TRAY_MENU_CLASS, Some(dock_wndproc))?;
        let hwnd = create_layered_popup(instance, TRAY_MENU_CLASS, "Glide-Dock 菜单", 1, 1)?;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, GetWindowLongPtrW(owner, GWLP_USERDATA));
        }
        let surface = match LayeredSurface::new(hwnd) {
            Ok(surface) => surface,
            Err(error) => {
                // Clear the borrowed userdata and destroy the HWND so a later
                // broadcast message cannot dereference freed DockWindowState.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
                return Err(error.into());
            }
        };
        Ok(Self {
            hwnd,
            focus: PopupFocus::default(),
            keyboard_cursor: None,
            surface,
            origin: Point::new(0.0, 0.0),
            width: 1,
            height: 1,
            canvas: None,
            root_frame: None,
            entries: Vec::new(),
            layout: dock_render::menu_layout(&dock_render::NoText, &[], 1.0),
            screen_position: Point::new(0.0, 0.0),
            child: None,
            hovered: None,
            child_hovered: None,
            visible: false,
        })
    }

    fn root_hit(&self, point: Point) -> Option<usize> {
        if !self.visible {
            return None;
        }
        let screen = Point::new(self.origin.x + point.x, self.origin.y + point.y);
        self.layout.hit(screen - self.screen_position)
    }

    fn child_hit(&self, point: Point) -> Option<usize> {
        let screen = Point::new(self.origin.x + point.x, self.origin.y + point.y);
        self.child
            .as_ref()
            .and_then(|child| child.layout.hit(screen - child.screen_position))
    }

    fn contains(&self, point: Point) -> bool {
        let screen = Point::new(self.origin.x + point.x, self.origin.y + point.y);
        self.visible
            && (self.layout.inside_bubble(screen - self.screen_position)
                || self.child.as_ref().is_some_and(|child| {
                    child.layout.inside_bubble(screen - child.screen_position)
                }))
    }

    fn child_contains(&self, point: Point) -> bool {
        let screen = Point::new(self.origin.x + point.x, self.origin.y + point.y);
        self.child
            .as_ref()
            .is_some_and(|child| child.layout.inside_bubble(screen - child.screen_position))
    }
}

impl Drop for TrayMenuView {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TRAY_MENU);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

impl DockApp {
    /// Opens the settings center on the UI thread.
    pub fn show_settings(&mut self) {
        self.open_settings();
    }

    pub(super) fn on_tray_event(&mut self, event: TrayEvent) {
        match event {
            TrayEvent::OpenSettings => self.show_settings(),
            TrayEvent::ShowMenu => self.open_tray_menu(),
            TrayEvent::ReAdd => self.restore_tray_after_taskbar(),
        }
    }

    pub(super) fn ensure_tray_installed(&mut self) {
        if self.shutdown_done || self.tray.is_none() {
            return;
        }
        if self.tray.as_ref().is_some_and(TrayIcon::is_installed) {
            self.reset_tray_retry();
            return;
        }
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        let result = tray.ensure_installed();
        match result {
            Ok(()) => {
                tracing::info!("notification-area icon restored");
                self.reset_tray_retry();
            }
            Err(error) => {
                tracing::warn!(%error, "could not restore notification-area icon");
                if !self.tray_retry_timer {
                    self.schedule_tray_retry();
                }
            }
        }
    }

    pub(super) fn restore_tray_after_taskbar(&mut self) {
        self.reset_tray_retry();
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        match tray.reinstall() {
            Ok(()) => tracing::info!("notification-area icon restored after Explorer restart"),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "could not restore notification-area icon after Explorer restart"
                );
                self.schedule_tray_retry();
            }
        }
        self.on_shell_changed();
    }

    pub(super) fn schedule_tray_retry(&mut self) {
        if self.shutdown_done
            || self.tray_retry_timer
            || self.tray.as_ref().is_none_or(TrayIcon::is_installed)
        {
            return;
        }
        let Some(delay) = tray_retry_delay(self.tray_retry_index) else {
            tracing::warn!(
                "notification-area retries exhausted; waiting for Explorer restart or autostart"
            );
            return;
        };
        let created = unsafe { SetTimer(Some(self.hwnd), TIMER_TRAY_RETRY, delay, None) };
        if created == 0 {
            tracing::warn!(delay, "could not schedule notification-area retry");
            return;
        }
        self.tray_retry_timer = true;
    }

    fn reset_tray_retry(&mut self) {
        if self.tray_retry_timer {
            self.kill_timer(TIMER_TRAY_RETRY);
        }
        self.tray_retry_timer = false;
        self.tray_retry_index = 0;
    }

    pub(super) fn on_tray_retry(&mut self) {
        self.tray_retry_timer = false;
        if self.shutdown_done || self.tray.is_none() {
            self.tray_retry_index = 0;
            return;
        }
        if self.tray.as_ref().is_some_and(TrayIcon::is_installed) {
            self.reset_tray_retry();
            return;
        }
        self.tray_retry_index += 1;
        self.ensure_tray_installed();
    }

    fn tray_root_entries(&self) -> Vec<MenuEntry> {
        vec![
            MenuEntry::submenu("外观", MenuIcon::Appearance),
            MenuEntry::submenu("背景效果", MenuIcon::Backdrop),
            MenuEntry::submenu("Dock 层级", MenuIcon::Layers),
            MenuEntry::submenu("渲染模式", MenuIcon::Settings),
            MenuEntry::Separator,
            MenuEntry::action("打开设置", MenuAction::OpenSettings, MenuIcon::Settings),
            MenuEntry::Separator,
            MenuEntry::action("退出", MenuAction::Quit, MenuIcon::Power),
        ]
    }

    fn tray_child_entries(&self, parent: usize) -> Option<Vec<MenuEntry>> {
        match parent {
            0 => Some(vec![
                MenuEntry::option(
                    "跟随系统",
                    MenuAction::ThemeSystem,
                    self.config.appearance.theme == ThemeMode::System,
                ),
                MenuEntry::option(
                    "浅色",
                    MenuAction::ThemeLight,
                    self.config.appearance.theme == ThemeMode::Light,
                ),
                MenuEntry::option(
                    "深色",
                    MenuAction::ThemeDark,
                    self.config.appearance.theme == ThemeMode::Dark,
                ),
            ]),
            1 => Some(
                BackgroundStyle::ALL
                    .into_iter()
                    .map(|style| {
                        MenuEntry::option(
                            style.label(),
                            MenuAction::Background(style),
                            self.config.appearance.background_style == style,
                        )
                    })
                    .collect(),
            ),
            2 => Some(vec![
                MenuEntry::option(
                    "桌面同级",
                    MenuAction::LayerDesktop,
                    self.config.appearance.layer == DockLayer::Desktop,
                ),
                MenuEntry::option(
                    "动态层级",
                    MenuAction::LayerDynamic,
                    self.config.appearance.layer == DockLayer::Dynamic,
                ),
                MenuEntry::option(
                    "始终置顶",
                    MenuAction::LayerTopmost,
                    self.config.appearance.layer == DockLayer::Topmost,
                ),
            ]),
            3 => Some(
                RenderMode::ALL
                    .into_iter()
                    .map(|mode| {
                        MenuEntry::option(
                            mode.label(),
                            MenuAction::Render(mode),
                            self.config.appearance.render_mode == mode,
                        )
                    })
                    .collect(),
            ),
            _ => None,
        }
    }

    fn open_tray_menu(&mut self) {
        if self.menu.is_some() {
            self.close_menu_immediately();
            self.sync_auto_hide_state();
        }
        self.close_tray_menu();
        let Some(cursor) = cursor_position() else {
            return;
        };
        match TrayMenuView::create(self.hwnd) {
            Ok(menu) => self.tray_menu = Some(menu),
            Err(error) => {
                tracing::warn!(%error, "could not create tray menu");
                return;
            }
        }
        let monitor = metrics_for_point(cursor);
        let entries = self.tray_root_entries();
        let layout = fit_menu_layout(
            &mut self.renderer,
            &entries,
            monitor.dpi_scale,
            monitor.work,
        );
        let scale = layout.scale;
        let placement = place_menu_bubble(
            cursor.x,
            cursor.y - (4.0 * scale).round() as i32,
            cursor.y + (4.0 * scale).round() as i32,
            (layout.bubble.x, layout.bubble.y),
            (layout.bubble.width, layout.bubble.height),
            monitor.work,
            8.0 * scale,
        );
        let screen_position = Point::new(placement.x as f32, placement.y as f32);

        let Some(menu) = self.tray_menu.as_mut() else {
            return;
        };
        menu.entries = entries;
        if let Some(frame) = menu.root_frame.as_mut() {
            frame.invalidate();
        }
        menu.layout = layout;
        menu.screen_position = screen_position;
        menu.child = None;
        menu.hovered = None;
        menu.child_hovered = None;
        menu.visible = true;
        let menu_hwnd = menu.hwnd;
        self.render_tray_menu();
        let Some(menu) = self.tray_menu.as_mut() else {
            return;
        };
        menu.focus = PopupFocus::acquire(menu_hwnd, self.persist);
        unsafe {
            let _ = SetTimer(Some(menu_hwnd), TIMER_TRAY_MENU, TRAY_MENU_POLL_MS, None);
            let _ = SetCapture(menu_hwnd);
        }
    }

    fn open_tray_child(&mut self, parent: usize) {
        let Some(entries) = self.tray_child_entries(parent) else {
            return;
        };
        let Some(menu) = self.tray_menu.as_mut() else {
            return;
        };
        let Some(row) = menu.layout.rows.iter().find(|row| row.entry == parent) else {
            return;
        };
        let root_bubble = menu.layout.bubble;
        let monitor = metrics_for_point(POINT {
            x: (menu.screen_position.x + root_bubble.center().x).round() as i32,
            y: (menu.screen_position.y + root_bubble.center().y).round() as i32,
        });
        let work = monitor.work;
        let layout = fit_menu_layout(&mut self.renderer, &entries, menu.layout.scale, work);
        let child_bubble = layout.bubble;
        let scale = layout.scale;
        let gap = 4.0 * scale;
        let pad = 8.0 * scale;
        let safe_left = work.left as f32 + pad;
        let safe_right = work.right as f32 - pad;
        let safe_top = work.top as f32 + pad;
        let safe_bottom = work.bottom as f32 - pad;

        let right = menu.screen_position.x + root_bubble.right() + gap;
        let mut screen_position = Point::new(
            right - child_bubble.left(),
            menu.screen_position.y + row.rect.top() - child_bubble.top(),
        );
        if screen_position.x + child_bubble.right() > safe_right {
            screen_position.x = menu.screen_position.x + root_bubble.left()
                - child_bubble.width
                - gap
                - child_bubble.left();
        }
        let min_x = safe_left - child_bubble.left();
        let max_x = (safe_right - child_bubble.right()).max(min_x);
        let min_y = safe_top - child_bubble.top();
        let max_y = (safe_bottom - child_bubble.bottom()).max(min_y);
        screen_position.x = screen_position.x.clamp(min_x, max_x);
        screen_position.y = screen_position.y.clamp(min_y, max_y);
        menu.child = Some(TraySubmenuView {
            parent,
            frame: None,
            entries,
            layout,
            screen_position,
        });
        menu.hovered = Some(parent);
        menu.child_hovered = None;
        self.render_tray_menu();
    }

    fn render_tray_menu(&mut self) {
        if !self.try_render_tray_menu() {
            self.close_tray_menu();
        }
    }
    fn try_render_tray_menu(&mut self) -> bool {
        let Some(menu) = self.tray_menu.as_mut() else {
            return false;
        };
        let Some(root) = self.renderer.render_menu_reusing(
            &dock_render::MenuScene {
                entries: &menu.entries,
                layout: &menu.layout,
                hovered: menu.hovered,
                pressed: None,
                palette: self.palette,
            },
            &mut menu.root_frame,
        ) else {
            return false;
        };
        let has_child = menu.child.is_some();
        let child = menu.child.as_mut().and_then(|child| {
            self.renderer
                .render_menu_reusing(
                    &dock_render::MenuScene {
                        entries: &child.entries,
                        layout: &child.layout,
                        hovered: menu.child_hovered,
                        pressed: None,
                        palette: self.palette,
                    },
                    &mut child.frame,
                )
                .map(|frame| (frame, child.screen_position))
        });

        if child.is_none() {
            if has_child {
                return false;
            }
            let origin_x = menu.screen_position.x.floor() as i32;
            let origin_y = menu.screen_position.y.floor() as i32;
            let width = root.width();
            let height = root.height();
            menu.canvas = None;
            if let Err(error) = menu.surface.present(width, height, root.data()) {
                tracing::warn!(%error,"could not present tray menu");
                return false;
            }
            if unsafe {
                SetWindowPos(
                    menu.hwnd,
                    Some(HWND_TOPMOST),
                    origin_x,
                    origin_y,
                    width as i32,
                    height as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
            }
            .is_err()
            {
                return false;
            }
            menu.origin = Point::new(origin_x as f32, origin_y as f32);
            menu.width = width;
            menu.height = height;
            return true;
        }
        let mut min_x = menu.screen_position.x;
        let mut min_y = menu.screen_position.y;
        let mut max_x = min_x + root.width() as f32;
        let mut max_y = min_y + root.height() as f32;
        if let Some((frame, pos)) = child {
            min_x = min_x.min(pos.x);
            min_y = min_y.min(pos.y);
            max_x = max_x.max(pos.x + frame.width() as f32);
            max_y = max_y.max(pos.y + frame.height() as f32);
        }
        let origin_x = min_x.floor() as i32;
        let origin_y = min_y.floor() as i32;
        let width = (max_x.ceil() as i32 - origin_x).max(1) as u32;
        let height = (max_y.ceil() as i32 - origin_y).max(1) as u32;

        let needs_alloc = menu
            .canvas
            .as_ref()
            .is_none_or(|canvas| canvas.width() != width || canvas.height() != height);
        if needs_alloc {
            let Some(new_canvas) = Pixmap::new(width, height) else {
                tracing::warn!("tray menu canvas allocation failed");
                return false;
            };
            menu.canvas = Some(new_canvas);
        }
        let Some(canvas) = menu.canvas.as_mut() else {
            return false;
        };
        canvas.fill(tiny_skia::Color::TRANSPARENT);
        let paint = PixmapPaint {
            opacity: 1.0,
            blend_mode: tiny_skia::BlendMode::SourceOver,
            quality: FilterQuality::Nearest,
        };
        canvas.draw_pixmap(
            (menu.screen_position.x - origin_x as f32).round() as i32,
            (menu.screen_position.y - origin_y as f32).round() as i32,
            root.as_ref(),
            &paint,
            Transform::identity(),
            None,
        );
        if let Some((frame, position)) = child {
            canvas.draw_pixmap(
                (position.x - origin_x as f32).round() as i32,
                (position.y - origin_y as f32).round() as i32,
                frame.as_ref(),
                &paint,
                Transform::identity(),
                None,
            );
        }
        if let Err(error) = menu.surface.present(width, height, canvas.data()) {
            tracing::warn!(%error,"could not present tray menu");
            return false;
        }
        if unsafe {
            SetWindowPos(
                menu.hwnd,
                Some(HWND_TOPMOST),
                origin_x,
                origin_y,
                width as i32,
                height as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        }
        .is_err()
        {
            return false;
        }
        menu.origin = Point::new(origin_x as f32, origin_y as f32);
        menu.width = width;
        menu.height = height;
        true
    }

    pub(super) fn close_tray_menu(&mut self) {
        let Some(menu) = self.tray_menu.as_mut() else {
            return;
        };
        unsafe {
            if GetCapture() == menu.hwnd {
                let _ = ReleaseCapture();
            }
        }
        menu.focus.restore(menu.hwnd);
        self.tray_menu = None;
        self.renderer.trim_auxiliary_caches();
    }

    fn on_tray_menu_move(&mut self, point: Point) {
        let Some(menu) = self.tray_menu.as_mut() else {
            return;
        };
        // Resizing the popup to include its child causes synthetic mouse
        // messages. Don't erase a keyboard highlight on those.
        if menu.keyboard_cursor.is_some() && cursor_position() == menu.keyboard_cursor {
            return;
        }
        menu.keyboard_cursor = None;
        let child_hit = menu.child_hit(point);
        let root_hit = menu.root_hit(point);
        if let Some(index) = child_hit {
            if menu.child_hovered != Some(index) {
                if let Some(menu) = self.tray_menu.as_mut() {
                    menu.child_hovered = Some(index);
                }
                self.render_tray_menu();
            }
            return;
        }
        // Keep the open submenu while the pointer crosses the gap/padding
        // between the parent row and the child card. Closing it on the first
        // pixel outside a row would make the submenu impossible to reach.
        if menu.child_contains(point) {
            if menu.child_hovered.is_some() {
                if let Some(menu) = self.tray_menu.as_mut() {
                    menu.child_hovered = None;
                }
                self.render_tray_menu();
            }
            return;
        }
        if let Some(index) = root_hit {
            let chevron = menu
                .entries
                .get(index)
                .is_some_and(|entry| matches!(entry, MenuEntry::Action { chevron: true, .. }));
            if chevron {
                if menu
                    .child
                    .as_ref()
                    .is_none_or(|child| child.parent != index)
                {
                    self.open_tray_child(index);
                }
            } else if menu.child.is_some() || menu.hovered != Some(index) {
                if let Some(menu) = self.tray_menu.as_mut() {
                    menu.child = None;
                    menu.child_hovered = None;
                    menu.hovered = Some(index);
                }
                self.render_tray_menu();
            }
            return;
        }
        let parent = menu.child.as_ref().map(|child| child.parent);
        if menu.hovered != parent || menu.child_hovered.is_some() {
            menu.child_hovered = None;
            menu.hovered = parent;
            self.render_tray_menu();
        }
    }

    fn on_tray_menu_click(&mut self, point: Point) {
        let Some(menu) = self.tray_menu.as_ref() else {
            return;
        };
        if let Some(index) = menu.child_hit(point) {
            self.activate_tray_row(index, true);
        } else if let Some(index) = menu.root_hit(point) {
            self.activate_tray_row(index, false);
        } else if !menu.contains(point) {
            self.close_tray_menu();
        }
    }

    fn activate_tray_row(&mut self, index: usize, in_child: bool) {
        let Some(menu) = self.tray_menu.as_ref() else {
            return;
        };
        let entry = if in_child {
            menu.child
                .as_ref()
                .and_then(|child| child.entries.get(index))
        } else {
            menu.entries.get(index)
        };
        let Some(action) = entry.and_then(MenuEntry::command) else {
            return;
        };
        if matches!(entry, Some(MenuEntry::Action { chevron: true, .. })) {
            self.open_tray_child(index);
        } else {
            self.close_tray_menu();
            self.perform_action(action);
        }
    }

    pub(super) fn on_tray_menu_key(&mut self, vk: u16) {
        if let Some(key) = MenuKey::parse(vk) {
            self.navigate_tray_menu(key);
        }
    }

    fn navigate_tray_menu(&mut self, key: MenuKey) {
        let Some(menu) = self.tray_menu.as_mut() else {
            return;
        };
        menu.keyboard_cursor = cursor_position();
        match key {
            MenuKey::Close => self.close_tray_menu(),
            MenuKey::Back => {
                if let Some(child) = menu.child.take() {
                    menu.hovered = Some(child.parent);
                    menu.child_hovered = None;
                    self.render_tray_menu();
                } else {
                    self.close_tray_menu();
                }
            }
            MenuKey::Open | MenuKey::Activate => {
                if let Some(child) = &menu.child {
                    if key == MenuKey::Activate
                        && let Some(index) = menu.child_hovered
                    {
                        self.activate_tray_row(index, true);
                    } else {
                        menu.child_hovered = MenuEntry::next_row(&child.entries, None, true);
                        self.render_tray_menu();
                    }
                } else if let Some(index) = menu.hovered {
                    if matches!(
                        menu.entries.get(index),
                        Some(MenuEntry::Action { chevron: true, .. })
                    ) {
                        self.open_tray_child(index);
                        self.navigate_tray_menu(MenuKey::Edge(true));
                    } else if key == MenuKey::Activate {
                        self.activate_tray_row(index, false);
                    }
                }
            }
            MenuKey::Step(_) | MenuKey::Edge(_) | MenuKey::Page(_) => {
                if let Some(child) = &menu.child {
                    menu.child_hovered = key.navigate(&child.entries, menu.child_hovered);
                } else {
                    menu.hovered = key.navigate(&menu.entries, menu.hovered);
                }
                self.render_tray_menu();
            }
        }
    }

    pub(super) fn handle_tray_menu_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_KEYDOWN => {
                if MenuKey::accept_keydown(wparam, lparam) {
                    self.on_tray_menu_key(wparam.0 as u16);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = (wparam.0 >> 16) as i16;
                if delta != 0 {
                    self.navigate_tray_menu(MenuKey::Step(delta < 0));
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                self.on_tray_menu_move(mouse_point(lparam));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                self.on_tray_menu_click(mouse_point(lparam));
                LRESULT(0)
            }
            WM_RBUTTONUP | WM_CLOSE => {
                self.close_tray_menu();
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_TRAY_MENU {
                    if key_down(VK_ESCAPE)
                        || self
                            .tray_menu
                            .as_ref()
                            .is_some_and(|menu| menu.focus.lost())
                    {
                        self.close_tray_menu();
                    } else if (key_down(VK_LBUTTON) || key_down(VK_RBUTTON))
                        && let (Some(cursor), Some(menu)) =
                            (cursor_position(), self.tray_menu.as_ref())
                    {
                        let local = Point::new(
                            cursor.x as f32 - menu.origin.x,
                            cursor.y as f32 - menu.origin.y,
                        );
                        if !menu.contains(local) {
                            self.close_tray_menu();
                        }
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                // Always validate the update region, otherwise Windows keeps
                // posting WM_PAINT for this window.
                let mut paint = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut paint);
                    let _ = EndPaint(hwnd, &paint);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_submenu_fits_short_high_dpi_work_areas() {
        crate::app::with_test_dock(3, |app| {
            let work = dock_platform_windows::WorkArea {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            };
            let entries = app.tray_child_entries(1).unwrap();
            let layout = fit_menu_layout(&mut app.renderer, &entries, 3.0, work);
            assert!(layout.bubble.height + 16.0 * layout.scale <= 600.01);
            assert_eq!(layout.rows.len(), BackgroundStyle::ALL.len());
            assert!(
                layout
                    .rows
                    .iter()
                    .all(|row| layout.hit(row.rect.center()) == Some(row.entry))
            );
        });
    }

    #[test]
    fn tray_all_materials_and_render_modes_remain_selectable() {
        crate::app::with_test_dock(3, |app| {
            let root = app.tray_root_entries();
            assert!(
                root.iter()
                    .any(|e| e.command() == Some(MenuAction::OpenSettings))
            );
            assert!(root.iter().any(|e| e.command() == Some(MenuAction::Quit)));
            for (index, choices) in [
                (
                    1,
                    BackgroundStyle::ALL
                        .into_iter()
                        .map(MenuAction::Background)
                        .collect::<Vec<_>>(),
                ),
                (
                    3,
                    RenderMode::ALL
                        .into_iter()
                        .map(MenuAction::Render)
                        .collect::<Vec<_>>(),
                ),
            ] {
                assert!(matches!(
                    root[index],
                    MenuEntry::Action { chevron: true, .. }
                ));
                let rows = app.tray_child_entries(index).unwrap();
                assert_eq!(
                    rows.iter()
                        .filter_map(MenuEntry::command)
                        .collect::<Vec<_>>(),
                    choices
                );
                assert_eq!(
                    rows.iter()
                        .filter(|e| matches!(e, MenuEntry::Action { checked: true, .. }))
                        .count(),
                    1
                );
            }
        });
    }
}
