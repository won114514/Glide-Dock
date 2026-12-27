//! Dock context menu lifecycle, animation, hit-testing, and HWND pooling.

use dock_core::events::DockCommand;
use dock_core::geometry::Point;
use dock_core::layout::insertion_index;
use dock_core::models::{DockLayer, ItemKind, LaunchType, is_recycle_bin_target};
use dock_core::state::{MenuAction, MenuEntry, MenuIcon, MenuTarget};
use dock_core::theme::ThemeMode;
use dock_platform_windows::{
    LayeredSurface, MENU_WINDOW_CLASS, create_layered_popup, cursor_position, is_window,
    metrics_for_point, place_menu_bubble, raise_topmost, register_class, screen_to_client,
};
use dock_render::{HitShape, MenuCanvas, MenuLayout, MenuScene};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetForegroundWindow, GetWindowLongPtrW, HTCLIENT,
    HTTRANSPARENT, HWND_TOPMOST, MA_NOACTIVATE, SW_HIDE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLOSE,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST, WM_RBUTTONUP,
};

use super::{
    DockApp, MENU_POLL_MS, MENU_TIMEOUT_SECS, TIMER_MENU, TIMER_TOOLTIP, WM_MOUSELEAVE, key_down,
    mouse_point, screen_point,
};
use crate::wndproc::dock_wndproc;

/// Reusable layered popup HWND paired with its DIB surface across menu opens.
pub(super) struct MenuWindowPool {
    hwnd: HWND,
    surface: LayeredSurface,
    canvas: Option<MenuCanvas>,
}

impl MenuWindowPool {
    fn create(owner: HWND, width: u32, height: u32) -> Option<Self> {
        let instance = register_class(MENU_WINDOW_CLASS, Some(dock_wndproc)).ok()?;
        let hwnd = create_layered_popup(
            instance,
            MENU_WINDOW_CLASS,
            "Glide-Dock 上下文菜单",
            width,
            height,
        )
        .ok()?;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, GetWindowLongPtrW(owner, GWLP_USERDATA));
        }
        let Ok(surface) = LayeredSurface::new(hwnd) else {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
            return None;
        };
        Some(Self {
            hwnd,
            surface,
            canvas: None,
        })
    }

    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(super) fn release_bitmap(&mut self) {
        self.surface.release_bitmap();
        self.canvas = None;
    }

    fn hide(&self) {
        if is_window(self.hwnd) {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

impl Drop for MenuWindowPool {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                if is_window(self.hwnd) {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
        }
    }
}

pub(super) struct MenuView {
    pool: MenuWindowPool,
    pub(super) entries: Vec<MenuEntry>,
    pub(super) layout: MenuLayout,
    pub(super) screen_origin: POINT,
    pub(super) flipped: bool,
    pub(super) insert_at: Option<usize>,
    canvas: Option<MenuCanvas>,
    pub(super) hovered: Option<usize>,
    pub(super) mouse_tracked: bool,
    pub(super) dirty: bool,
    pub(super) last_alpha: u8,
    pub(super) last_offset: i32,
    pub(super) closing: bool,
}

impl MenuView {
    pub(super) fn hwnd(&self) -> HWND {
        self.pool.hwnd()
    }

    fn hit(&self, point: Point) -> Option<usize> {
        if self.closing {
            return None;
        }
        self.layout.hit(point)
    }

    fn contains(&self, point: Point) -> bool {
        !self.closing
            && HitShape {
                rect: self.layout.bubble,
                radius: self.layout.radius,
            }
            .contains(point)
    }
}

impl DockApp {
    fn acquire_menu_pool(&mut self, width: u32, height: u32) -> Option<MenuWindowPool> {
        if let Some(pool) = self.menu_pool.take().filter(|pool| is_window(pool.hwnd())) {
            return Some(pool);
        }
        MenuWindowPool::create(self.hwnd, width, height)
    }

    /// Hides the active menu popup and keeps its HWND/DIB surface pooled for reuse.
    pub(super) fn park_menu_window(&mut self) {
        if let Some(mut menu) = self.menu.take() {
            menu.pool.canvas = menu.canvas.take();
            menu.pool.hide();
            self.menu_pool = Some(menu.pool);
        }
        self.menu_pressed = None;
        self.menu_opened_at = None;
        self.menu_foreground = None;
        self.state.menu_open = false;
        self.kill_timer(TIMER_MENU);
    }

    fn icon_menu_entries(&self, item: &dock_core::DockItem) -> Vec<MenuEntry> {
        let mut entries = vec![MenuEntry::action(
            "自定义图标...",
            MenuAction::CustomizeIcon(item.id),
            MenuIcon::Image,
        )];
        if item.custom_icon.is_some() {
            let label = if self.config.appearance.icon_pack.is_empty() {
                "恢复默认图标"
            } else {
                "恢复图标包/默认"
            };
            entries.push(MenuEntry::action(
                label,
                MenuAction::ResetIcon(item.id),
                MenuIcon::Reset,
            ));
        }
        entries
    }

    fn build_menu_entries(&self, target: MenuTarget) -> Vec<MenuEntry> {
        let locked = self.config.behavior.locked;
        match target {
            MenuTarget::Item(id) => {
                let remove_entry = if locked {
                    MenuEntry::disabled("从 Dock 移除（已锁定）", MenuIcon::Lock)
                } else {
                    MenuEntry::danger("从 Dock 移除", MenuAction::Remove(id), MenuIcon::Trash)
                };
                let item = self.config.items.iter().find(|item| item.id == id);
                if let Some(bin) = item.filter(|item| is_recycle_bin_target(&item.target_path)) {
                    let mut entries = vec![
                        MenuEntry::action("打开", MenuAction::Activate(id), MenuIcon::Open),
                        MenuEntry::action(
                            "清空回收站",
                            MenuAction::EmptyRecycleBin,
                            MenuIcon::Trash,
                        ),
                    ];
                    entries.extend(self.icon_menu_entries(bin));
                    entries.push(MenuEntry::Separator);
                    entries.push(remove_entry);
                    return entries;
                }
                let is_app = item.is_some_and(|item| item.kind == ItemKind::Application);
                let is_packaged =
                    item.is_some_and(|item| item.launch_type == LaunchType::PackagedApp);
                let is_running = self.state.running.contains(&id);
                match item.map(|item| item.kind) {
                    Some(ItemKind::Separator) => vec![remove_entry],
                    Some(ItemKind::Widget) => {
                        let mut entries = vec![MenuEntry::action(
                            "打开",
                            MenuAction::Activate(id),
                            MenuIcon::Open,
                        )];
                        if let Some(widget) = item {
                            entries.extend(self.icon_menu_entries(widget));
                        }
                        entries.push(MenuEntry::Separator);
                        entries.push(remove_entry);
                        entries
                    }
                    _ => {
                        let mut entries = Vec::new();
                        if is_app && is_running && self.config.behavior.focus_running_window {
                            entries.push(MenuEntry::action(
                                "切换到窗口",
                                MenuAction::Activate(id),
                                MenuIcon::Open,
                            ));
                            entries.push(MenuEntry::action(
                                "打开新窗口",
                                MenuAction::LaunchNewWindow(id),
                                MenuIcon::NewWindow,
                            ));
                        } else {
                            entries.push(MenuEntry::action(
                                "打开",
                                MenuAction::Activate(id),
                                MenuIcon::Open,
                            ));
                        }
                        if is_app && !is_packaged {
                            entries.push(MenuEntry::action(
                                "以管理员身份运行",
                                MenuAction::RunAsAdmin(id),
                                MenuIcon::Shield,
                            ));
                        }
                        entries.push(MenuEntry::action(
                            "打开文件位置",
                            MenuAction::OpenLocation(id),
                            MenuIcon::Folder,
                        ));
                        if let Some(entry_item) = item {
                            entries.extend(self.icon_menu_entries(entry_item));
                        }
                        entries.push(MenuEntry::Separator);
                        entries.push(remove_entry);
                        entries
                    }
                }
            }
            MenuTarget::Background => {
                vec![
                    MenuEntry::action("设置...", MenuAction::OpenSettings, MenuIcon::Settings),
                    MenuEntry::Separator,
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
                ]
            }
        }
    }

    pub(super) fn open_menu(&mut self, target: MenuTarget, point: Point) {
        self.pending_mouse_move = None;
        if self.menu.is_some() {
            self.close_menu_immediately();
        }
        let scale = self.monitor.dpi_scale;
        let insert_at = match target {
            MenuTarget::Background => {
                Some(self.viewport_offset + insertion_index(&self.layout.icons, point.x))
            }
            MenuTarget::Item(_) => None,
        };
        let entries = self.build_menu_entries(target);
        let layout = self.renderer.menu_layout_cached(&entries, scale);
        let mut canvas = self.menu_pool.as_mut().and_then(|pool| {
            let mut cached = pool.canvas.take()?;
            cached.invalidate();
            Some(cached)
        });
        let Some(pixels) = self.renderer.render_menu_reusing(
            &MenuScene {
                entries: &entries,
                layout: &layout,
                hovered: None,
                pressed: None,
                palette: self.palette,
            },
            &mut canvas,
        ) else {
            return;
        };

        let item_rect = match target {
            MenuTarget::Item(id) => self
                .config
                .items
                .iter()
                .position(|item| item.id == id)
                .and_then(|index| self.to_visible_slot(index))
                .and_then(|slot| self.layout.icons.get(slot).copied()),
            MenuTarget::Background => None,
        };
        let anchor_x = item_rect.map_or(point.x, |icon| icon.center().x);
        let (anchor_top, anchor_bottom) = match target {
            MenuTarget::Item(_) => {
                let top = item_rect.map_or(self.layout.dock.top(), |icon| {
                    icon.top().min(self.layout.dock.top())
                }) - 8.0 * scale;
                let bottom = item_rect.map_or(self.layout.dock.bottom(), |icon| {
                    icon.bottom().max(self.layout.dock.bottom())
                }) + 8.0 * scale;
                (top, bottom)
            }
            MenuTarget::Background => (point.y - 6.0 * scale, point.y + 6.0 * scale),
        };

        let win_w = pixels.width();
        let win_h = pixels.height();
        let screen_anchor_x = self.window_origin.0 + anchor_x.round() as i32;
        let screen_anchor_top = self.window_origin.1 + anchor_top.round() as i32;
        let screen_anchor_bottom = self.window_origin.1 + anchor_bottom.round() as i32;
        let monitor = metrics_for_point(POINT {
            x: screen_anchor_x,
            y: screen_anchor_top,
        });
        let placement = place_menu_bubble(
            screen_anchor_x,
            screen_anchor_top,
            screen_anchor_bottom,
            (layout.bubble.x, layout.bubble.y),
            (layout.bubble.width, layout.bubble.height),
            monitor.work,
            8.0 * scale,
        );
        let x = placement.x;
        let y = placement.y;

        let Some(mut pool) = self.acquire_menu_pool(win_w, win_h) else {
            return;
        };
        if let Err(error) = pool.surface.present_alpha(win_w, win_h, pixels.data(), 0) {
            tracing::warn!(%error,"menu staging failed");
            return;
        }
        self.menu_failures = 0;
        let slide_dir = if placement.flipped { -1 } else { 1 };
        let initial_offset = (8.0 * scale).round() as i32 * slide_dir;
        if let Err(error) = unsafe {
            SetWindowPos(
                pool.hwnd,
                Some(HWND_TOPMOST),
                x,
                y + initial_offset,
                win_w as i32,
                win_h as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        } {
            tracing::warn!(%error,"could not show menu");
            return;
        }
        raise_topmost(pool.hwnd, true);

        self.menu = Some(MenuView {
            pool,
            entries,
            layout,
            screen_origin: POINT { x, y },
            flipped: placement.flipped,
            insert_at,
            canvas,
            hovered: None,
            mouse_tracked: false,
            dirty: true,
            last_alpha: 0,
            last_offset: initial_offset,
            closing: false,
        });
        self.menu_spring.set_target(1.0);
        self.state.menu_open = true;
        self.menu_pressed = None;
        self.menu_opened_at = Some(self.now());
        let foreground = unsafe { GetForegroundWindow() };
        self.menu_foreground = (!foreground.0.is_null()).then_some(foreground);
        self.state.tooltip.index = None;
        self.tooltip_spring.set_target(0.0);
        self.kill_timer(TIMER_TOOLTIP);
        self.tooltip_timer = false;
        self.state.hovered = None;
        self.motion.set_pointer(self.now(), None, None);
        self.kill_timer(TIMER_MENU);
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_MENU, MENU_POLL_MS, None);
        }
        self.apply_dock_layer();
        self.wake_animation();
    }

    fn update_menu_hover(&mut self, point: Point) {
        let Some(menu) = self.menu.as_ref() else {
            return;
        };
        if menu.closing {
            return;
        }
        let hovered = menu.hit(point);
        if hovered == menu.hovered {
            return;
        }
        if let Some(menu) = self.menu.as_mut() {
            menu.hovered = hovered;
        }
        self.rerender_menu();
    }

    fn rerender_menu(&mut self) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if menu.closing {
            return;
        }
        let hovered = menu.hovered;
        let pressed = self.menu_pressed.filter(|entry| Some(*entry) == hovered);
        if self
            .renderer
            .render_menu_reusing(
                &MenuScene {
                    entries: &menu.entries,
                    layout: &menu.layout,
                    hovered,
                    pressed,
                    palette: self.palette,
                },
                &mut menu.canvas,
            )
            .is_none()
        {
            return;
        }
        menu.dirty = true;
        self.wake_animation();
    }

    pub(super) fn handle_menu_window_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_MOUSEMOVE => {
                if let Some(menu) = self.menu.as_mut()
                    && !menu.mouse_tracked
                {
                    let mut event = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if unsafe { TrackMouseEvent(&mut event) }.is_ok() {
                        menu.mouse_tracked = true;
                    }
                }
                self.update_menu_hover(mouse_point(lparam));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let mut needs_redraw = false;
                if let Some(menu) = self.menu.as_mut() {
                    menu.mouse_tracked = false;
                    if menu.hovered.take().is_some() {
                        needs_redraw = true;
                    }
                }
                if self.menu_pressed.take().is_some() {
                    needs_redraw = true;
                }
                if needs_redraw {
                    self.rerender_menu();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if self.menu.as_ref().is_some_and(|menu| menu.closing) {
                    return LRESULT(0);
                }
                let point = mouse_point(lparam);
                if let Some(entry) = self.menu_hit(point) {
                    self.menu_pressed = Some(entry);
                    self.rerender_menu();
                } else if !self.menu.as_ref().is_some_and(|menu| menu.contains(point)) {
                    self.close_menu();
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let pressed = self.menu_pressed.take();
                if let Some(entry) = pressed
                    && self.menu_hit(mouse_point(lparam)) == Some(entry)
                {
                    self.activate_menu_entry(entry);
                } else if pressed.is_some() {
                    self.rerender_menu();
                }
                LRESULT(0)
            }
            WM_RBUTTONUP | WM_CLOSE => {
                self.close_menu();
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_NCHITTEST => {
                let client = screen_to_client(hwnd, screen_point(lparam));
                let point = Point::new(client.x as f32, client.y as f32);
                if self.menu.as_ref().is_some_and(|menu| menu.contains(point)) {
                    LRESULT(HTCLIENT as isize)
                } else {
                    LRESULT(HTTRANSPARENT as isize)
                }
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn menu_hit(&self, point: Point) -> Option<usize> {
        self.menu.as_ref().and_then(|menu| menu.hit(point))
    }

    fn activate_menu_entry(&mut self, index: usize) {
        let (action, insert_at) = match self.menu.as_ref() {
            Some(menu) => {
                let action = menu.entries.get(index).and_then(|entry| match entry {
                    MenuEntry::Action {
                        action,
                        disabled: false,
                        ..
                    } => Some(*action),
                    MenuEntry::Action { disabled: true, .. } | MenuEntry::Separator => None,
                });
                (action, menu.insert_at)
            }
            None => (None, None),
        };
        let Some(action) = action else {
            return;
        };
        if matches!(action, MenuAction::Quit) {
            self.quit();
            return;
        }
        self.close_menu();
        self.perform_menu_action(action, insert_at);
    }

    pub(super) fn perform_action(&mut self, action: MenuAction) {
        self.perform_menu_action(action, None);
    }

    fn perform_menu_action(&mut self, action: MenuAction, insert_at: Option<usize>) {
        match action {
            MenuAction::Activate(id) => self.dispatch(DockCommand::Activate { id }),
            MenuAction::LaunchNewWindow(id) => self.launch_new_window(id),
            MenuAction::RunAsAdmin(id) => self.run_as_admin(id),
            MenuAction::OpenLocation(id) => self.dispatch(DockCommand::OpenItemLocation { id }),
            MenuAction::CustomizeIcon(id) => self.begin_pick_custom_icon(id),
            MenuAction::ResetIcon(id) => {
                self.reset_item_icon(id);
            }
            MenuAction::Remove(id) => self.dispatch(DockCommand::RemoveItem { id }),
            MenuAction::OpenSettings => self.open_settings(),
            MenuAction::AddStartWidget => self.add_start_widget(insert_at),
            MenuAction::AddSeparator => self.add_separator(insert_at),
            MenuAction::AddStoreApp => self.begin_store_scan(insert_at),
            MenuAction::AddSystemItem => self.begin_system_scan(insert_at),
            MenuAction::EmptyRecycleBin => self.empty_recycle_bin(),
            MenuAction::ThemeSystem => self.set_theme(ThemeMode::System),
            MenuAction::ThemeLight => self.set_theme(ThemeMode::Light),
            MenuAction::ThemeDark => self.set_theme(ThemeMode::Dark),
            MenuAction::Background(style) => self.set_background_style(style),
            MenuAction::LayerDesktop => self.set_layer(DockLayer::Desktop),
            MenuAction::LayerDynamic => self.set_layer(DockLayer::Dynamic),
            MenuAction::LayerTopmost => self.set_layer(DockLayer::Topmost),
            MenuAction::Quit => self.quit(),
            MenuAction::Noop => {}
        }
    }

    pub(super) fn close_menu(&mut self) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if menu.closing {
            return;
        }
        menu.closing = true;
        self.state.menu_open = false;
        self.menu_pressed = None;
        self.menu_opened_at = None;
        self.menu_foreground = None;
        self.menu_right_down = false;
        self.menu_spring.set_target(0.0);
        self.kill_timer(TIMER_MENU);
        self.wake_animation();
    }

    pub(super) fn close_menu_immediately(&mut self) {
        let was_open = self.menu.is_some();
        self.park_menu_window();
        self.menu_right_down = false;
        self.menu_spring.set_target(0.0);
        self.menu_spring.settle();
        self.apply_dock_layer();
        if was_open && !self.frames.active() {
            self.arm_idle_trim_timers();
        }
    }

    pub(super) fn on_menu_timer(&mut self) {
        let Some(menu) = self.menu.as_ref() else {
            self.kill_timer(TIMER_MENU);
            return;
        };
        if menu.closing {
            self.kill_timer(TIMER_MENU);
            return;
        }
        let mut menu_age = 0.0;
        if let Some(opened) = self.menu_opened_at {
            menu_age = self.now() - opened;
            if menu_age >= MENU_TIMEOUT_SECS {
                self.close_menu();
                return;
            }
        }
        // Give the foreground a moment to settle after the opening click; the
        // dock itself never activates, so a change after that means the user
        // switched to another window.
        let foreground = unsafe { GetForegroundWindow() };
        if menu_age >= 0.25
            && let Some(expected) = self.menu_foreground
            && !foreground.0.is_null()
            && foreground != expected
        {
            self.close_menu();
            return;
        }
        let escape = key_down(VK_ESCAPE);
        if escape {
            self.close_menu();
            return;
        }
        let Some(cursor) = cursor_position() else {
            return;
        };
        let menu_client = screen_to_client(menu.hwnd(), cursor);
        let menu_point = Point::new(menu_client.x as f32, menu_client.y as f32);
        let over_menu = menu.contains(menu_point);
        if !over_menu && menu.hovered.is_some() {
            if let Some(menu) = self.menu.as_mut() {
                menu.hovered = None;
            }
            self.rerender_menu();
        }
        let client = screen_to_client(self.hwnd, cursor);
        let point = Point::new(client.x as f32, client.y as f32);
        let over_dock = self.layout.hit_background(point) || self.hit_icon(point).is_some();
        if over_menu || over_dock {
            return;
        }
        if key_down(VK_LBUTTON) || key_down(VK_RBUTTON) {
            self.close_menu();
        }
    }

    pub(super) fn present_menu(&mut self) {
        if self.try_present_menu() {
            self.menu_failures = 0;
            return;
        }
        if let Some(menu) = &mut self.menu {
            menu.dirty = true;
        }
        self.menu_failures += 1;
        if self.menu_failures >= 3 {
            self.menu_failures = 0;
            self.close_menu_immediately();
        }
    }

    fn try_present_menu(&mut self) -> bool {
        let Some(menu) = &mut self.menu else {
            return true;
        };
        let opacity = self.menu_spring.value().clamp(0.0, 1.0);
        let alpha = (opacity * 255.0).round() as u8;
        let slide_dir = if menu.flipped { -1 } else { 1 };
        let offset = ((1.0 - opacity) * 8.0 * self.monitor.dpi_scale).round() as i32 * slide_dir;
        let moved = offset != menu.last_offset;
        let origin = POINT {
            x: menu.screen_origin.x,
            y: menu.screen_origin.y + offset,
        };
        if !menu.dirty && (menu.last_alpha != alpha || moved) {
            let updated = menu
                .pool
                .surface
                .update_alpha_and_position(alpha, moved.then_some(origin));
            if updated.is_ok() {
                menu.last_alpha = alpha;
                menu.last_offset = offset;
                return true;
            }
        }
        if moved
            && unsafe {
                SetWindowPos(
                    menu.pool.hwnd,
                    None,
                    origin.x,
                    origin.y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE,
                )
            }
            .is_err()
        {
            return false;
        }
        if menu.dirty || menu.last_alpha != alpha {
            let Some(pixmap) = menu.canvas.as_ref().map(MenuCanvas::pixmap) else {
                return false;
            };
            if let Err(error) = menu.pool.surface.present_alpha(
                pixmap.width(),
                pixmap.height(),
                pixmap.data(),
                alpha,
            ) {
                tracing::warn!(%error, "could not present menu");
                return false;
            }
            menu.dirty = false;
            menu.last_alpha = alpha;
        }
        menu.last_offset = offset;
        true
    }
}
