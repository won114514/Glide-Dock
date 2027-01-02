//! Dock context menu lifecycle, animation, hit-testing, and HWND pooling.

use dock_core::events::DockCommand;
use dock_core::geometry::Point;
use dock_core::layout::insertion_index;
use dock_core::models::{DockLayer, ItemKind, LaunchType, RenderMode, is_recycle_bin_target};
use dock_core::state::{MenuAction, MenuEntry, MenuIcon, MenuTarget};
use dock_core::theme::ThemeMode;
use dock_platform_windows::{
    LayeredSurface, MENU_WINDOW_CLASS, ResolvedEntry, create_layered_popup, cursor_position,
    is_window, metrics_for_point, place_menu_bubble, raise_topmost, register_class,
    screen_to_client,
};
use dock_render::{HitShape, MenuCanvas, MenuLayout, MenuScene};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HTCLIENT, HTTRANSPARENT,
    HWND_TOPMOST, MA_NOACTIVATE, SW_HIDE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_RBUTTONUP,
    WindowFromPoint,
};

use super::input::{MenuKey, MenuPicker, PopupFocus};
use super::{
    DockApp, MENU_POLL_MS, MENU_TIMEOUT_SECS, TIMER_MENU, TIMER_TOOLTIP, WM_MOUSELEAVE, key_down,
    mouse_point, screen_point,
};
use crate::wndproc::dock_wndproc;

/// The normal menu and the tray use the same visible work-area budget.
pub(super) fn fit_menu_layout(
    renderer: &mut dock_render::Renderer,
    entries: &[MenuEntry],
    scale: f32,
    work: dock_platform_windows::WorkArea,
) -> MenuLayout {
    let layout = renderer.menu_layout_cached(entries, scale);
    let pad = 16.0 * layout.scale;
    let factor = (work.width() as f32 / (layout.bubble.width + pad))
        .min(work.height() as f32 / (layout.bubble.height + pad));
    if factor < 1.0 {
        renderer.menu_layout_cached(entries, layout.scale * factor)
    } else {
        layout
    }
}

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
    focus: PopupFocus,
    pub(super) target: MenuTarget,
    keyboard_cursor: Option<POINT>,
    waiting_for: Option<MenuIcon>,
    picker: Option<MenuPicker>,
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

    fn selected_picker_index(&self) -> Option<usize> {
        let selected = self
            .hovered
            .and_then(|i| self.entries.get(i))
            .and_then(MenuEntry::command);
        if let Some(MenuAction::Pick(i)) = selected {
            Some(i)
        } else {
            None
        }
    }

    fn refresh_picker(&mut self) {
        let Some(picker) = &self.picker else {
            return;
        };
        self.entries = picker.rows();
        // Controls and placeholders can change between pages. Preserve the
        // measured geometry so the row under the pointer never jumps.
        for row in &mut self.layout.rows {
            row.clickable = self
                .entries
                .get(row.entry)
                .and_then(MenuEntry::command)
                .is_some();
        }
        if let Some(canvas) = &mut self.canvas {
            canvas.invalidate();
        }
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
        self.cancel_picker_scans();
        if let Some(mut menu) = self.menu.take() {
            menu.focus.restore(menu.hwnd());
            menu.pool.canvas = menu.canvas.take();
            menu.pool.hide();
            self.menu_pool = Some(menu.pool);
        }
        self.menu_pressed = None;
        self.menu_opened_at = None;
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
        let insert_at = match target {
            MenuTarget::Background => {
                Some(self.viewport_offset + insertion_index(&self.layout.icons, point.x))
            }
            MenuTarget::Item(_) => None,
        };
        self.show_menu(
            target,
            point,
            self.build_menu_entries(target),
            insert_at,
            None,
        );
    }

    pub(super) fn accept_picker_result(&self, icon: MenuIcon) -> bool {
        self.menu.as_ref().is_some_and(|menu| {
            !menu.closing && menu.waiting_for == Some(icon) && !menu.focus.lost()
        })
    }

    pub(super) fn open_item_picker(
        &mut self,
        entries: Vec<ResolvedEntry>,
        at: Option<usize>,
        icon: MenuIcon,
    ) {
        let Some(menu) = &self.menu else {
            return;
        };
        if entries.is_empty() {
            self.close_menu();
            let label = if icon == MenuIcon::StoreApp {
                "商店应用"
            } else {
                "系统项"
            };
            self.set_error(format!("未找到可添加的{label}"));
            return;
        }
        let anchor = POINT {
            x: menu.screen_origin.x + menu.layout.bubble.center().x.round() as i32,
            y: menu.screen_origin.y
                + if menu.flipped {
                    menu.layout.bubble.top().round() as i32
                } else {
                    menu.layout.bubble.bottom().round() as i32
                },
        };
        let point = Point::new(
            (anchor.x - self.window_origin.0) as f32,
            (anchor.y - self.window_origin.1) as f32,
        );
        let work = metrics_for_point(anchor).work;
        let probe = self.renderer.menu_layout_cached(
            &[MenuEntry::disabled("", icon), MenuEntry::Separator],
            self.monitor.dpi_scale,
        );
        let picker = MenuPicker::new(entries, icon, &probe, (work.bottom - work.top) as f32);
        self.show_menu(
            MenuTarget::Background,
            point,
            picker.rows(),
            at,
            Some(picker),
        );
    }

    fn show_menu(
        &mut self,
        target: MenuTarget,
        point: Point,
        entries: Vec<MenuEntry>,
        insert_at: Option<usize>,
        picker: Option<MenuPicker>,
    ) {
        self.pending_mouse_move = None;
        self.close_tray_menu();
        let sizing = picker.as_ref().map(MenuPicker::sizing_rows);
        let layout = fit_menu_layout(
            &mut self.renderer,
            sizing.as_deref().unwrap_or(&entries),
            self.monitor.dpi_scale,
            self.monitor.work,
        );
        let scale = layout.scale;
        let opened_with_keyboard = self.state.keyboard_focused
            && self.state.keyboard_selected.is_some()
            || self
                .menu
                .as_ref()
                .is_some_and(|old| old.keyboard_cursor.is_some());
        let hovered = if opened_with_keyboard {
            MenuEntry::next_row(&entries, None, true)
        } else {
            None
        };
        let mut canvas = self.menu_pool.as_mut().and_then(|pool| pool.canvas.take());
        if let Some(cached) = &mut canvas {
            cached.invalidate();
        }
        let Some(pixels) = self.renderer.render_menu_reusing(
            &MenuScene {
                entries: &entries,
                layout: &layout,
                hovered,
                pressed: None,
                palette: self.palette,
            },
            &mut canvas,
        ) else {
            return;
        };

        let replacing = self.menu.is_some();
        match target {
            MenuTarget::Item(id) if replacing => {
                let start = self.viewport_offset.min(self.config.items.len());
                let end = (start + self.visible_item_count).min(self.config.items.len());
                self.motion.retarget_hover(
                    self.now(),
                    id,
                    point,
                    &self.config.items[start..end],
                    &self.geometry,
                    &self.metrics,
                );
            }
            MenuTarget::Item(id) => self.motion.hold_hover(id),
            MenuTarget::Background => self.motion.release_hover(self.now()),
        }
        let item_rect = match target {
            MenuTarget::Item(id) => self
                .motion
                .menu_target_bounds(id, &self.geometry, &self.metrics)
                .or_else(|| {
                    self.config
                        .items
                        .iter()
                        .position(|item| item.id == id)
                        .and_then(|index| self.to_visible_slot(index))
                        .and_then(|slot| self.layout.icons.get(slot).copied())
                }),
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

        // Transfer the live popup, including its focus lease and opacity. A
        // failed replacement should never leave a hidden modal menu behind.
        self.cancel_picker_scans();
        let (mut pool, mut focus, initial_alpha) = if let Some(old) = self.menu.take() {
            (old.pool, old.focus, old.last_alpha)
        } else {
            let Some(pool) = self.acquire_menu_pool(win_w, win_h) else {
                self.motion.cancel_hover_hold();
                self.resume_after_menu_close();
                return;
            };
            (pool, PopupFocus::default(), 0)
        };
        let rollback = |app: &mut DockApp, focus: &mut PopupFocus, hwnd| {
            focus.restore(hwnd);
            app.close_menu_immediately();
            app.motion.cancel_hover_hold();
            app.resume_after_menu_close();
        };
        if let Err(error) = pool
            .surface
            .present_alpha(win_w, win_h, pixels.data(), initial_alpha)
        {
            tracing::warn!(%error,"menu staging failed");
            rollback(self, &mut focus, pool.hwnd);
            return;
        }
        self.menu_failures = 0;
        let slide_dir = if placement.flipped { -1 } else { 1 };
        let initial_offset =
            ((1.0 - initial_alpha as f32 / 255.0) * 8.0 * scale).round() as i32 * slide_dir;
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
            rollback(self, &mut focus, pool.hwnd);
            return;
        }
        raise_topmost(pool.hwnd, true);

        let menu_hwnd = pool.hwnd;
        self.menu = Some(MenuView {
            pool,
            focus,
            target,
            keyboard_cursor: opened_with_keyboard.then(cursor_position).flatten(),
            waiting_for: None,
            picker,
            entries,
            layout,
            screen_origin: POINT { x, y },
            flipped: placement.flipped,
            insert_at,
            canvas,
            hovered,
            mouse_tracked: false,
            dirty: true,
            last_alpha: initial_alpha,
            last_offset: initial_offset,
            closing: false,
        });
        self.menu_spring.set_target(1.0);
        self.state.menu_open = true;
        self.menu_pressed = None;
        self.menu_opened_at = Some(self.now());
        // Keyboard summons already receive keys on the main window.
        if let Some(menu) = &mut self.menu
            && (!replacing || menu.focus.lost())
        {
            menu.focus =
                PopupFocus::acquire(menu_hwnd, self.persist && !self.state.keyboard_focused);
        }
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
        self.animate();
    }

    fn update_menu_hover(&mut self, point: Point) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if menu.closing {
            return;
        }
        if menu.keyboard_cursor.is_some() && menu.keyboard_cursor == cursor_position() {
            return;
        }
        menu.keyboard_cursor = None;
        let hovered = menu.hit(point);
        if hovered == menu.hovered {
            return;
        }
        menu.hovered = hovered;
        self.menu_opened_at = Some(self.now());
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
            WM_KEYDOWN => {
                if MenuKey::accept_keydown(wparam, lparam) {
                    self.on_menu_key(wparam.0 as u16);
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CHAR => {
                self.on_menu_char(wparam);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                self.on_menu_wheel((wparam.0 >> 16) as i16);
                LRESULT(0)
            }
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
                    if menu.keyboard_cursor.is_none() && menu.hovered.take().is_some() {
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
                    if let Some(menu) = self.menu.as_mut() {
                        menu.keyboard_cursor = None;
                        menu.hovered = Some(entry);
                    }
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
            WM_RBUTTONUP if self.menu_right_down => {
                self.menu_right_down = false;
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

    pub(super) fn on_menu_char(&mut self, wparam: WPARAM) {
        let Some(ch) = char::from_u32(wparam.0 as u32) else {
            return;
        };
        let Some(menu) = self.menu.as_mut().filter(|view| !view.closing) else {
            return;
        };
        let current = menu.selected_picker_index();
        let Some((row, changed)) = menu
            .picker
            .as_mut()
            .and_then(|picker| picker.find_initial(ch, current))
        else {
            return;
        };
        if changed {
            menu.refresh_picker();
        }
        menu.keyboard_cursor = cursor_position();
        menu.hovered = Some(row);
        self.menu_pressed = None;
        self.menu_opened_at = Some(self.now());
        self.rerender_menu();
    }

    pub(super) fn on_menu_key(&mut self, vk: u16) {
        let Some(key) = MenuKey::parse(vk) else {
            return;
        };
        self.menu_opened_at = Some(self.now());
        let Some(menu) = self.menu.as_mut().filter(|view| !view.closing) else {
            return;
        };
        self.menu_pressed = None;
        match key {
            MenuKey::Close | MenuKey::Back => self.close_menu(),
            MenuKey::Activate => {
                if let Some(index) = menu.hovered {
                    self.activate_menu_entry(index);
                }
            }
            MenuKey::Step(_) | MenuKey::Edge(_) | MenuKey::Page(_) => {
                menu.keyboard_cursor = cursor_position();
                let current = menu.selected_picker_index();
                if let Some(picker) = &mut menu.picker {
                    let (index, refresh) = picker.navigate(key, current);
                    if refresh {
                        menu.refresh_picker();
                    }
                    menu.hovered = Some(index);
                } else {
                    menu.hovered = key.navigate(&menu.entries, menu.hovered);
                }
                self.rerender_menu();
            }
            MenuKey::Open => {}
        }
    }

    pub(super) fn on_menu_wheel(&mut self, delta: i16) {
        let Some(picker) = self.menu.as_mut().and_then(|menu| menu.picker.as_mut()) else {
            return;
        };
        let pages = picker.wheel(delta);
        if pages != 0 {
            self.turn_picker_page(pages);
        }
    }

    fn turn_picker_page(&mut self, pages: isize) {
        let Some(menu) = self.menu.as_mut().filter(|view| !view.closing) else {
            return;
        };
        if !menu
            .picker
            .as_mut()
            .is_some_and(|picker| picker.turn(pages))
        {
            return;
        }
        menu.refresh_picker();
        menu.keyboard_cursor = None;
        menu.hovered = cursor_position().and_then(|cursor| {
            let pt = screen_to_client(menu.hwnd(), cursor);
            menu.hit(Point::new(pt.x as f32, pt.y as f32))
        });
        self.menu_pressed = None;
        self.menu_opened_at = Some(self.now());
        self.rerender_menu();
    }

    fn activate_menu_entry(&mut self, index: usize) {
        let Some(menu) = self.menu.as_mut().filter(|view| !view.closing) else {
            return;
        };
        let Some(action) = menu.entries.get(index).and_then(MenuEntry::command) else {
            return;
        };
        let insert_at = menu.insert_at;
        match action {
            MenuAction::PickerPage(pages) => self.turn_picker_page(isize::from(pages)),
            MenuAction::Pick(item) => {
                let Some(entry) = menu
                    .picker
                    .as_ref()
                    .and_then(|picker| picker.get(item))
                    .cloned()
                else {
                    return;
                };
                self.close_menu();
                self.add_picker_entry(insert_at, entry);
            }
            MenuAction::AddStoreApp | MenuAction::AddSystemItem => {
                // Keep this menu alive until discovery completes. Esc, switching
                // windows or opening a different menu invalidates a late result.
                let icon = if action == MenuAction::AddStoreApp {
                    MenuIcon::StoreApp
                } else {
                    MenuIcon::Folder
                };
                menu.waiting_for = Some(icon);
                menu.entries[index] = MenuEntry::disabled("正在查找…", icon);
                menu.layout.rows[index].clickable = false;
                menu.hovered = None;
                if let Some(canvas) = &mut menu.canvas {
                    canvas.invalidate();
                }
                self.rerender_menu();
                self.perform_menu_action(action, insert_at);
            }
            MenuAction::Quit => self.quit(),
            _ => {
                self.close_menu();
                self.perform_menu_action(action, insert_at);
            }
        }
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
            MenuAction::Render(mode) => self.set_render_mode(mode),
            MenuAction::LayerDesktop => self.set_layer(DockLayer::Desktop),
            MenuAction::LayerDynamic => self.set_layer(DockLayer::Dynamic),
            MenuAction::LayerTopmost => self.set_layer(DockLayer::Topmost),
            MenuAction::Quit => self.quit(),
            MenuAction::Pick(_) | MenuAction::PickerPage(_) | MenuAction::Noop => {}
        }
    }

    fn set_render_mode(&mut self, mode: RenderMode) {
        if self.config.appearance.render_mode == mode {
            return;
        }
        self.config.appearance.render_mode = mode;
        self.refresh_glass_state();
        self.update_native_glass();
        self.sync_live_refraction();
        self.mark_dirty();
        self.save_now();
        self.sync_settings_values();
        self.animate();
    }

    pub(super) fn close_menu(&mut self) {
        self.cancel_picker_scans();
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if menu.closing {
            return;
        }
        menu.closing = true;
        menu.focus.restore(menu.hwnd());
        self.menu_pressed = None;
        self.menu_opened_at = None;
        self.menu_right_down = false;
        self.menu_spring.set_target(0.0);
        self.kill_timer(TIMER_MENU);
        self.wake_animation();
    }

    /// Called after the popup has actually faded out. The mouse need not have
    /// moved since dismissal, so use the current topmost hit, not the old hover.
    pub(super) fn resume_after_menu_close(&mut self) {
        self.motion.release_hover(self.now());
        self.state.clear_pointer();
        if self.window_visible && !self.dock_hidden && self.reveal_spring.spring.target > 0.0 {
            if self.state.keyboard_focused && self.state.keyboard_selected.is_some() {
                self.sync_keyboard_hover_feedback();
            } else if let Some(cursor) = cursor_position()
                && unsafe { WindowFromPoint(cursor) } == self.hwnd
            {
                let local = screen_to_client(self.hwnd, cursor);
                let point = Point::new(local.x as f32, local.y as f32);
                if self.presented_clip.is_none_or(|clip| point.y < clip)
                    && self.hit_shapes.iter().any(|shape| shape.contains(point))
                {
                    self.apply_mouse_move(point);
                }
            }
        }
        self.animate();
    }

    pub(super) fn close_menu_immediately(&mut self) {
        let was_open = self.menu.is_some();
        self.park_menu_window();
        if was_open {
            self.motion.cancel_hover_hold();
            self.animate();
        }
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
        if let Some(opened) = self.menu_opened_at {
            let menu_age = self.now() - opened;
            if menu_age >= MENU_TIMEOUT_SECS {
                self.close_menu();
                return;
            }
        }
        if menu.focus.lost() {
            self.close_menu();
            if self.state.keyboard_focused {
                self.dismiss_keyboard_summon(false);
            }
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
        if !over_menu && menu.keyboard_cursor.is_none() && menu.hovered.is_some() {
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
        let offset = ((1.0 - opacity) * 8.0 * menu.layout.scale).round() as i32 * slide_dir;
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_HOME};

    #[test]
    fn context_menu_keeps_the_presented_capsule_until_actual_dismissal() {
        crate::app::with_test_dock(5, |app| {
            app.config.appearance.render_mode = RenderMode::Cpu;
            app.config.motion.enabled = true;
            app.config.motion.hover_preset = dock_core::HoverPreset::GlideZoom;
            app.apply_motion_config();
            assert!(app.stage_frame());
            let point = app.layout.icons[2].center();
            app.motion.set_pointer(0.0, Some(point), Some(2));
            let tick = |app: &mut DockApp, now| {
                app.motion.update(
                    now,
                    0.033,
                    &app.config.items,
                    &app.geometry,
                    &app.metrics,
                    &app.state.running,
                )
            };
            let shown = tick(app, 0.033);
            assert!(shown.layout_scales[2] > 1.0);
            app.motion.mark_presented(&shown);
            let target = app.config.items[2].id;
            app.open_menu(MenuTarget::Item(target), point);
            assert!(app.state.menu_open);
            app.on_mouse_leave();
            assert_eq!(tick(app, 0.1).layout_scales, shown.layout_scales);
            app.on_menu_key(VK_DOWN.0);
            assert_eq!(app.menu.as_ref().unwrap().hovered, Some(0));
            app.on_menu_key(VK_ESCAPE.0);
            assert!(app.state.menu_open);
            assert_eq!(tick(app, 0.2).layout_scales, shown.layout_scales);
            app.park_menu_window();
            app.resume_after_menu_close();
            assert!(!app.state.menu_open);
            assert_eq!(tick(app, app.now() + 1.0).layout_scales, vec![1.0; 5]);
        });
    }

    #[test]
    fn stale_wake_empty_results_and_focus_loss_never_leave_a_live_subscription() {
        crate::app::with_test_dock(3, |app| {
            app.open_menu(MenuTarget::Background, Point::new(0.0, 0.0));
            app.store_scan_pending = true;
            app.pending_store_insert_at = Some(2);
            app.menu.as_mut().unwrap().waiting_for = Some(MenuIcon::StoreApp);
            app.on_store_apps(); // Wake with no result from the current generation.
            assert!(app.store_scan_pending);
            assert_eq!(app.pending_store_insert_at, Some(2));
            app.open_item_picker(Vec::new(), Some(2), MenuIcon::StoreApp);
            assert!(app.menu.as_ref().unwrap().closing);
            assert!(!app.store_scan_pending);
            assert!(app.pending_store_insert_at.is_none());
            assert!(!app.accept_picker_result(MenuIcon::StoreApp));
            app.close_menu_immediately();
            app.state.keyboard_focused = true;
            app.state.keyboard_selected = Some(0);
            app.open_menu(MenuTarget::Item(1), Point::new(0.0, 0.0));
            assert_eq!(app.menu.as_ref().unwrap().hovered, Some(0));
            app.handle_message(
                app.hwnd,
                windows::Win32::UI::WindowsAndMessaging::WM_ACTIVATE,
                WPARAM(0),
                LPARAM(0),
            );
            assert!(!app.state.keyboard_focused);
            assert!(app.menu.as_ref().unwrap().closing);
            app.close_menu_immediately();
        });
    }

    #[test]
    fn picker_reuses_popup_and_keyboard_binding_tracks_absolute_indices() {
        crate::app::with_test_dock(2, |app| {
            app.open_menu(MenuTarget::Background, Point::new(0.0, 0.0));
            let popup = app.menu.as_ref().unwrap().hwnd();
            let items = (0..59)
                .map(|i| ResolvedEntry::packaged_app(format!("Store {i}"), format!("Pkg_{i}!App")))
                .collect();
            app.open_item_picker(items, Some(1), MenuIcon::StoreApp);
            let picker = app.menu.as_ref().unwrap();
            assert_eq!(picker.hwnd(), popup);
            assert_eq!(picker.insert_at, Some(1));
            for (key, index) in [(VK_END, 58), (VK_HOME, 0)] {
                app.on_menu_key(key.0);
                let menu = app.menu.as_ref().unwrap();
                assert_eq!(
                    menu.entries[menu.hovered.unwrap()].command(),
                    Some(MenuAction::Pick(index))
                );
                for row in &menu.layout.rows {
                    assert_eq!(row.clickable, menu.entries[row.entry].command().is_some());
                }
            }
            app.close_menu_immediately();
            assert!(!app.accept_picker_result(MenuIcon::StoreApp));
        });
    }
}
