//! Dock command dispatch, item mutations, launching, persistence, and font sync.

use std::path::Path;
use std::sync::Arc;

use dock_core::DockState;
use dock_core::events::DockCommand;
use dock_core::models::{DockItem, DockLayer, ItemKind, LaunchType};
use dock_platform_windows::{
    ResolvedEntry, RunningWindowAction, WindowTracker, cursor_position,
    focus_or_toggle_running_app, load_font_catalog, open_path, open_start_menu, pick_store_app,
    release_mouse, reveal, trim_working_set,
};
use dock_render::icons::IconMap;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{
    DockApp, RUNNING_DEBOUNCE_MS, SAVE_DEBOUNCE_MS, TIMER_RUNNING, TIMER_SAVE, compute_unresolved,
    palette_for, resolve_theme,
};

pub(super) fn insert_item_at(
    items: &mut Vec<DockItem>,
    item: DockItem,
    at: Option<usize>,
) -> usize {
    let index = at.unwrap_or(items.len()).min(items.len());
    items.insert(index, item);
    index
}

impl DockApp {
    /// Single entry point for user intents.
    pub fn dispatch(&mut self, command: DockCommand) {
        match command {
            DockCommand::AddPaths { paths, at } => self.add_paths(paths, at),
            DockCommand::RemoveItem { id } => self.remove_item(id),
            DockCommand::MoveItem { from, to } => self.move_item(from, to),
            DockCommand::Activate { id } => {
                tracing::debug!(id, "activate command");
                self.activate(id);
            }
            DockCommand::OpenItemLocation { id } => self.open_item_location(id),
            DockCommand::OpenMenu { target, at } => self.open_menu(target, at),
        }
    }

    fn add_paths(&mut self, paths: Vec<String>, at: Option<usize>) {
        if paths.is_empty() {
            return;
        }
        // `.lnk` resolution runs on a dedicated STA worker; the drop handler
        // must never block the message loop on COM or a slow network path.
        self.resolve_service.request(paths, at);
    }

    pub(super) fn on_paths_resolved(&mut self) {
        let batches = self.resolve_service.drain();
        if batches.is_empty() {
            return;
        }
        for batch in batches {
            self.add_resolved(batch.at, batch.entries);
        }
    }

    pub(super) fn begin_store_scan(&mut self, at: Option<usize>) {
        if self.store_scan_pending {
            return;
        }
        self.store_scan_pending = true;
        self.pending_store_insert_at = at;
        self.store_apps.request();
        tracing::info!("store app scan requested");
    }

    pub(super) fn on_store_apps(&mut self) {
        self.store_scan_pending = false;
        let insert_at = self.pending_store_insert_at.take();
        let Some(apps) = self.store_apps.drain().into_iter().last() else {
            return;
        };
        if apps.is_empty() {
            self.set_error("未找到可添加的商店应用".to_string());
            return;
        }
        let Some(at) = cursor_position() else {
            return;
        };
        let Some(index) = pick_store_app(self.hwnd, &apps, at) else {
            return;
        };
        let app = &apps[index];
        if self
            .config
            .items
            .iter()
            .any(|item| item.target_path.eq_ignore_ascii_case(&app.aumid))
        {
            self.set_error("该商店应用已在 Dock 中".to_string());
            return;
        }
        let entry = ResolvedEntry::packaged_app(app.display_name.clone(), app.aumid.clone());
        self.add_resolved(insert_at, vec![entry]);
    }

    pub(super) fn add_start_widget(&mut self, at: Option<usize>) {
        if self
            .config
            .items
            .iter()
            .any(|item| item.kind == ItemKind::Widget && item.target_path == "start_menu")
        {
            self.set_error("开始菜单已经在 Dock 中".to_string());
            return;
        }
        let mut item = DockItem::widget(0, "开始菜单", "start_menu");
        item.id = self.config.allocate_id();
        self.insert_builtin(item, at);
    }

    pub(super) fn add_separator(&mut self, at: Option<usize>) {
        let mut item = DockItem::separator(0);
        item.id = self.config.allocate_id();
        self.insert_builtin(item, at);
    }

    fn insert_builtin(&mut self, item: DockItem, at: Option<usize>) {
        let id = item.id;
        let index = insert_item_at(&mut self.config.items, item, at);
        self.state.hovered = None;
        self.state.pressed = None;
        self.state.tooltip.index = None;
        self.state.unresolved.remove(&id);
        self.relayout_window(self.window_visible);
        self.mark_dirty();
        self.apply_dock_layer();
        self.animate();
        tracing::info!(%id, index, "built-in dock item added");
    }

    fn add_resolved(&mut self, at: Option<usize>, entries: Vec<ResolvedEntry>) {
        let start = at
            .unwrap_or(self.config.items.len())
            .min(self.config.items.len());
        let mut added: Vec<u32> = Vec::new();
        let mut insert_at = start;
        for resolved in entries {
            if resolved.target_path.trim().is_empty() {
                continue;
            }
            if self
                .config
                .items
                .iter()
                .any(|item| item.target_path.eq_ignore_ascii_case(&resolved.target_path))
            {
                continue;
            }
            let id = self.config.allocate_id();
            let item = resolved.into_item(id);
            if item.launch_type != LaunchType::PackagedApp && !Path::new(&item.target_path).exists()
            {
                self.state.unresolved.insert(id);
            }
            self.config
                .items
                .insert(insert_at.min(self.config.items.len()), item);
            added.push(id);
            insert_at += 1;
        }
        if added.is_empty() {
            return;
        }
        self.state.hovered = None;
        self.state.tooltip.index = None;
        self.relayout_window(self.window_visible);
        self.request_icons_by_ids(&added);
        self.mark_dirty();
        self.animate();
        tracing::info!(count = added.len(), "items added");
    }

    fn remove_item(&mut self, id: u32) {
        let Some(index) = self.config.items.iter().position(|item| item.id == id) else {
            return;
        };
        self.config.items.remove(index);
        self.icons.remove(id);
        self.state.running.remove(&id);
        self.state.unresolved.remove(&id);
        self.state.hovered = None;
        self.state.pressed = None;
        self.state.drag = None;
        self.state.tooltip.index = None;
        self.motion.set_pointer(self.now(), self.state.cursor, None);
        self.tooltip_spring.set_target(0.0);
        release_mouse();
        self.relayout_window(self.window_visible);
        self.mark_dirty();
        self.animate();
        tracing::info!(id, "item removed");
    }

    fn move_item(&mut self, from: usize, to: usize) {
        let length = self.config.items.len();
        if from >= length || length == 0 {
            return;
        }
        let hovered_id = self
            .state
            .hovered
            .and_then(|index| self.config.items.get(index).map(|item| item.id));
        let to = to.min(length - 1);
        if from == to {
            return;
        }
        let old_items = self.config.items.clone();
        let old_geometry = self.geometry.clone();
        let moved_id = old_items.get(from).map(|item| item.id).unwrap_or(0);
        let item = self.config.items.remove(from);
        self.config.items.insert(to, item);

        self.state.hovered =
            hovered_id.and_then(|id| self.config.items.iter().position(|item| item.id == id));
        self.relayout_window(self.window_visible);
        self.motion.commit_drag_reorder(
            &old_items,
            &self.config.items,
            &old_geometry,
            &self.geometry,
            moved_id,
            None,
        );
        self.motion
            .set_pointer(self.now(), self.state.cursor, self.state.hovered);
        self.mark_dirty();
        self.animate();
    }

    pub(super) fn move_item_with_motion(
        &mut self,
        from: usize,
        to: usize,
        dropped_center_x: Option<f32>,
    ) {
        let length = self.config.items.len();
        if from >= length || length == 0 {
            return;
        }
        let hovered_id = self
            .state
            .hovered
            .and_then(|index| self.config.items.get(index).map(|item| item.id));
        let to = to.min(length - 1);
        if from == to {
            return;
        }
        let old_items = self.config.items.clone();
        let old_geometry = self.geometry.clone();
        let moved_id = old_items.get(from).map(|item| item.id).unwrap_or(0);
        let item = self.config.items.remove(from);
        self.config.items.insert(to, item);

        self.state.hovered =
            hovered_id.and_then(|id| self.config.items.iter().position(|item| item.id == id));
        self.relayout_window(self.window_visible);
        self.motion.commit_drag_reorder(
            &old_items,
            &self.config.items,
            &old_geometry,
            &self.geometry,
            moved_id,
            dropped_center_x,
        );
        self.motion
            .set_pointer(self.now(), self.state.cursor, self.state.hovered);
        self.mark_dirty();
        self.animate();
    }

    fn activate(&mut self, id: u32) {
        let Some(item) = self.config.items.iter().find(|item| item.id == id).cloned() else {
            return;
        };
        if item.kind == ItemKind::Separator {
            return;
        }
        if item.kind == ItemKind::Widget {
            let result = match item.target_path.as_str() {
                "start_menu" => open_start_menu(),
                _ => Err("未知的小组件".to_string()),
            };
            if let Err(error) = result {
                self.set_error(format!("无法执行「{}」：{error}", item.label()));
            }
            return;
        }
        if item.kind == ItemKind::Application && self.config.behavior.focus_running_window {
            match focus_or_toggle_running_app(
                item.target_path.trim(),
                self.prev_foreground,
                &self.own_hwnds(),
            ) {
                RunningWindowAction::Focused | RunningWindowAction::Minimized => {
                    self.animate();
                    return;
                }
                RunningWindowAction::NotFound => {}
            }
        }
        self.launch_new_window(id);
    }

    pub(super) fn launch_new_window(&mut self, id: u32) {
        let Some(item) = self.config.items.iter().find(|item| item.id == id).cloned() else {
            return;
        };
        if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
            return;
        }
        let confirmed = item.kind != ItemKind::Application
            || self.state.running.contains(&id)
            || WindowTracker::has_visible_window(item.target_path.trim());
        self.motion.begin_launch(self.now(), id, confirmed);
        self.animate();
        self.launcher.request(&item);
    }

    pub(super) fn run_as_admin(&mut self, id: u32) {
        let Some(item) = self.config.items.iter().find(|item| item.id == id).cloned() else {
            return;
        };
        if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
            return;
        }
        let confirmed = self.state.running.contains(&id)
            || WindowTracker::has_visible_window(item.target_path.trim());
        self.motion.begin_launch(self.now(), id, confirmed);
        self.animate();
        self.launcher.request_admin(&item);
    }

    pub(super) fn on_launch_results(&mut self) {
        let results = self.launcher.drain();
        for (id, result) in results {
            match result {
                Ok(()) => {
                    tracing::info!(id, "launcher accepted request");
                }
                Err(error) => {
                    self.motion.launch_failed(self.now(), id, &self.metrics);
                    // A failed relaunch must not clear a dot for an app that is
                    // still running.
                    let still_running = self
                        .config
                        .items
                        .iter()
                        .find(|item| item.id == id)
                        .is_some_and(|item| WindowTracker::has_visible_window(&item.target_path));
                    if !still_running {
                        self.state.running.remove(&id);
                    }
                    let label = self
                        .config
                        .items
                        .iter()
                        .find(|item| item.id == id)
                        .map_or_else(|| "应用".to_string(), |item| item.label().to_string());
                    tracing::error!(id, %error, "launch failed");
                    self.set_error(format!("无法启动「{label}」：{error}"));
                    self.animate();
                }
            }
        }
    }

    pub(super) fn on_window_event(&mut self) {
        if self.running_timer {
            return;
        }
        let timer = unsafe { SetTimer(Some(self.hwnd), TIMER_RUNNING, RUNNING_DEBOUNCE_MS, None) };
        if timer == 0 {
            // Timer creation failed; fall back to a synchronous refresh rather
            // than silently losing the event.
            self.refresh_running();
        } else {
            self.running_timer = true;
        }
    }

    fn open_item_location(&mut self, id: u32) {
        let Some(item) = self.config.items.iter().find(|item| item.id == id) else {
            return;
        };
        if let Err(error) = reveal(item) {
            self.set_error(format!("无法打开文件位置：{error}"));
        }
    }

    pub(super) fn mark_dirty(&mut self) {
        if !self.persist {
            return;
        }
        if self.read_only {
            if !self.read_only_warned {
                self.read_only_warned = true;
                tracing::warn!("configuration is read-only; changes will not be saved");
            }
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SAVE);
            let _ = SetTimer(Some(self.hwnd), TIMER_SAVE, SAVE_DEBOUNCE_MS, None);
        }
        self.save_timer = true;
    }

    pub(super) fn save_now(&mut self) {
        self.kill_timer(TIMER_SAVE);
        self.save_timer = false;
        if !self.persist || self.read_only {
            return;
        }
        if let Err(error) = self.store.save(&self.config) {
            tracing::error!(%error, "failed to save configuration");
        }
    }

    pub(super) fn reload_config(&mut self) -> bool {
        match self.store.load() {
            Ok(outcome) => {
                for warning in &outcome.warnings {
                    tracing::warn!("{warning}");
                }
                self.read_only = outcome.read_only;
                self.config = outcome.config;
                self.state = DockState::default();
                self.state.unresolved = compute_unresolved(&self.config);
                self.motion.reset_items();
                self.apply_motion_config();
                self.icon_generation = self.icon_generation.wrapping_add(1);
                self.icon_service.set_generation(self.icon_generation);
                self.icons = IconMap::new();
                self.close_menu_immediately();
                self.sync_dock_font();
                self.theme = resolve_theme(self.config.appearance.theme);
                self.palette = palette_for(&self.config, self.theme);
                if self.config.appearance.layer != DockLayer::Topmost {
                    self.last_non_topmost_layer = self.config.appearance.layer;
                }
                self.manual_hidden = false;
                self.hotkeys_suspended = false;
                self.refresh_glass_state();
                self.relayout_window(self.window_visible);
                self.refresh_fullscreen_state();
                self.apply_dock_layer_with_force(true);
                self.sync_hotkeys(true);
                self.sync_auto_hide_state();
                self.sync_edge_poll_timer();
                self.request_all_icons();
                self.animate();
                tracing::info!("configuration reloaded");
                true
            }
            Err(error) => {
                self.set_error(format!("重新加载配置失败：{error}"));
                false
            }
        }
    }

    pub(super) fn sync_dock_font(&mut self) {
        let next_zh = self.config.appearance.dock_font.clone();
        let next_en = self.config.appearance.dock_font_en.clone();
        if next_zh == self.active_dock_font && next_en == self.active_dock_font_en {
            return;
        }
        self.close_menu_immediately();
        self.tray_menu = None;
        self.font_catalog = load_font_catalog();
        self.renderer
            .set_text_backend(Arc::new(crate::text::NativeText::for_dock_fonts(
                &next_zh,
                &next_en,
                &self.font_catalog,
            )));
        self.renderer.trim_caches();
        self.presenter.trim();
        self.active_dock_font = next_zh.clone();
        self.active_dock_font_en = next_en.clone();
        if next_zh.is_system() && (next_en.is_system() || next_en.is_follow_zh()) {
            trim_working_set();
        }
    }

    pub(super) fn open_config_dir(&mut self) {
        let directory = self.store.directory();
        if let Err(error) = std::fs::create_dir_all(&directory) {
            self.set_error(format!("无法创建配置目录：{error}"));
            return;
        }
        if let Err(error) = open_path(&directory.to_string_lossy()) {
            self.set_error(format!("无法打开配置目录：{error}"));
        }
    }
}
