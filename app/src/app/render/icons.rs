use super::*;

impl DockApp {
    pub(crate) fn on_icons_ready(&mut self) {
        let Some(service) = self.icon_service.get() else {
            return;
        };
        let results = service.drain();
        if results.is_empty() {
            return;
        }
        let by_id = (results.len() > 4).then(|| {
            self.config
                .items
                .iter()
                .map(|item| (item.id, item))
                .collect::<std::collections::HashMap<_, _>>()
        });
        let mut changed = false;
        for result in results {
            if result.generation != self.icon_generation {
                continue;
            }
            let item = match &by_id {
                Some(items) => items.get(&result.item_id).copied(),
                None => self
                    .config
                    .items
                    .iter()
                    .find(|item| item.id == result.item_id),
            };
            let Some(item) = item else { continue };
            if let Some(image) = result.image {
                if let Some(pixmap) = icon_to_pixmap(image) {
                    let source_key = item_icon_source_key(item);
                    self.icons.insert_requested(
                        result.item_id,
                        source_key.as_deref(),
                        self.requested_icon_size,
                        pixmap,
                    );
                    changed = true;
                }
            } else if let Some(error) = result.error {
                tracing::debug!(item = result.item_id, %error, "icon unavailable");
            }
        }
        if let Some(slot) = self.next_icon_slot.take() {
            self.fill_icon_requests(Some(slot));
        }
        if changed {
            self.presenter.prune_dead_textures();
            self.animate_background();
        }
    }

    /// Retain the current viewport and its scroll margin when idle. Keep the
    /// old pixels until a smaller asynchronous replacement succeeds.
    pub(super) fn downgrade_icons(&mut self) {
        if self.items_overflow() && !self.icons.is_empty() {
            let keep = viewport_items(
                &self.config.items,
                self.viewport_offset,
                self.visible_item_count,
            )
            .map(|item| item.id)
            .collect();
            self.icons.trim_to_ids(&keep);
            self.presenter.prune_dead_textures();
        }
        let size = Self::desired_icon_size(&self.metrics);
        if size >= self.requested_icon_size {
            return;
        }
        self.requested_icon_size = size;
        self.advance_icon_generation();
        self.request_viewport_icons();
    }

    pub(in crate::app) fn desired_icon_size(metrics: &Metrics) -> u32 {
        let raw = (metrics.icon * metrics.max_factor).ceil() as u32;
        if raw <= 64 {
            64
        } else if raw <= 96 {
            96
        } else if raw <= 128 {
            128
        } else if raw <= 160 {
            160
        } else if raw <= 192 {
            192
        } else {
            256
        }
    }

    pub(in crate::app) fn advance_icon_generation(&mut self) {
        self.icon_generation = self.icon_generation.wrapping_add(1);
        self.next_icon_slot = None;
        if let Some(service) = self.icon_service.get() {
            service.set_generation(self.icon_generation);
        }
    }

    pub(in crate::app) fn request_viewport_icons(&mut self) {
        self.fill_icon_requests(None);
    }

    pub(super) fn fill_icon_requests(&mut self, resume: Option<usize>) {
        if self.icons_suspended {
            return;
        }
        let mut requests = missing_icons(
            &self.config.items,
            self.viewport_offset,
            self.visible_item_count,
            &self.icons,
            self.requested_icon_size,
            resume.unwrap_or(0),
        )
        .peekable();
        // Avoid starting a worker for a Dock with only built-in widgets.
        // An existing worker still needs to drop obsolete prefetch requests.
        let service = if requests.peek().is_some() {
            Some(self.icon_service())
        } else {
            self.icon_service.get()
        };
        if let Some(service) = service {
            service.fill_viewport(
                &mut requests.by_ref().map(|(_, id, paths)| (id, paths)),
                self.requested_icon_size,
                resume.is_none(),
            );
        }
        // Huge displays can fit more items than the bounded request queue.
        self.next_icon_slot = requests.next().map(|(slot, _, _)| slot);
    }

    /// Re-extract stateful Shell icons even when the disk cache is warm.
    pub(in crate::app) fn refresh_icon(&self, id: u32) {
        if self.icons_suspended {
            return;
        }
        if let Some(item) = self.config.items.iter().find(|item| item.id == id) {
            let paths = item_icon_paths(item);
            if !paths.is_empty() {
                self.icon_service().request_fresh(
                    id,
                    paths,
                    self.requested_icon_size,
                    self.icon_generation,
                );
            }
        }
    }
}
// Prioritize the pixels needed for the current frame, then prefetch nearby
// items. Each index appears exactly once, including at either scroll limit.
fn viewport_items(
    items: &[DockItem],
    offset: usize,
    visible: usize,
) -> impl Iterator<Item = &DockItem> {
    const MARGIN: usize = 8;
    let start = offset.min(items.len());
    let end = start.saturating_add(visible).min(items.len());
    items[start..end]
        .iter()
        .chain(items[start.saturating_sub(MARGIN)..start].iter().rev())
        .chain(items[end..end.saturating_add(MARGIN).min(items.len())].iter())
}

pub(super) fn missing_icons<'a>(
    items: &'a [DockItem],
    offset: usize,
    visible: usize,
    icons: &'a IconMap,
    size: u32,
    start_slot: usize,
) -> impl Iterator<Item = (usize, u32, Vec<String>)> + 'a {
    viewport_items(items, offset, visible)
        .enumerate()
        .skip(start_slot)
        .filter_map(move |(slot, item)| {
            if icons.has_size(item.id, size) {
                return None;
            }
            let paths = item_icon_paths(item);
            (!paths.is_empty()).then_some((slot, item.id, paths))
        })
}

fn item_icon_source_key(item: &DockItem) -> Option<String> {
    if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
        return None;
    }
    if item.launch_type == LaunchType::PackagedApp {
        let aumid = item.target_path.trim();
        (!aumid.is_empty()).then(|| format!("shell:AppsFolder\\{aumid}"))
    } else if let Some(location) = &item.icon_location
        && !location.trim().is_empty()
    {
        Some(location.clone())
    } else {
        let target = item.target_path.trim();
        (!target.is_empty()).then(|| target.to_string())
    }
}

fn item_icon_paths(item: &DockItem) -> Vec<String> {
    if item.kind == ItemKind::Separator || item.kind == ItemKind::Widget {
        return Vec::new();
    }
    let mut paths = Vec::new();
    if item.launch_type == LaunchType::PackagedApp {
        let aumid = item.target_path.trim();
        if !aumid.is_empty() {
            paths.push(format!("shell:AppsFolder\\{aumid}"));
        }
    } else {
        if let Some(location) = &item.icon_location
            && !location.trim().is_empty()
        {
            paths.push(location.clone());
        }
        if !item.target_path.trim().is_empty() {
            paths.push(item.target_path.clone());
        }
    }
    paths
}
