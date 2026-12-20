//! Debounced visible-window matching. Only the UI thread mutates DockState.

use std::collections::BTreeSet;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dock_core::LockRecover;
use dock_core::models::ItemKind;
use dock_platform_windows::VisibleWindowIndex;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::{DockApp, WM_APP_RUNNING_READY};

type Targets = Arc<[(u32, String)]>;

#[derive(Default)]
struct Mailbox {
    targets: Targets,
    ready: Option<BTreeSet<u32>>,
}

impl Mailbox {
    fn replace(&mut self, targets: Targets) {
        self.targets = targets;
        self.ready = None;
    }

    fn publish(&mut self, targets: &Targets, running: BTreeSet<u32>) -> bool {
        // A new configuration may reuse an ID for an entirely different path.
        // Pointer identity is the version of this immutable target list.
        Arc::ptr_eq(&self.targets, targets) && self.ready.replace(running).is_none()
    }
}

pub(super) struct RunningScan {
    shared: Arc<Mutex<Mailbox>>,
    wake: SyncSender<()>,
}

impl RunningScan {
    fn new(owner: isize) -> Self {
        // A scan in progress needs at most one follow-up, even in a burst of
        // window events. The worker always reads the newest list after waking.
        let (wake, requests) = mpsc::sync_channel(1);
        let shared = Arc::new(Mutex::new(Mailbox::default()));
        let worker = Arc::clone(&shared);
        let result = thread::Builder::new()
            .name("glide-window-scan".into())
            .spawn(move || {
                while requests.recv().is_ok() {
                    let targets = Arc::clone(&worker.lock_recover().targets);
                    if targets.is_empty() {
                        continue;
                    }
                    let running = scan(&targets);
                    if !worker.lock_recover().publish(&targets, running) {
                        continue;
                    }
                    // A full message queue should not strand the final update.
                    loop {
                        let state = worker.lock_recover();
                        if state.ready.is_none()
                            || unsafe {
                                PostMessageW(
                                    Some(HWND(owner as *mut _)),
                                    WM_APP_RUNNING_READY,
                                    WPARAM(0),
                                    LPARAM(0),
                                )
                            }
                            .is_ok()
                        {
                            break;
                        }
                        drop(state);
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            });
        if let Err(error) = result {
            tracing::warn!(%error, "window scanner unavailable, using synchronous fallback");
        }
        Self { shared, wake }
    }
}

impl Drop for RunningScan {
    fn drop(&mut self) {
        // Invalidate in-flight work without waiting for another process.
        self.shared.lock_recover().replace(Arc::default());
    }
}

fn scan(targets: &[(u32, String)]) -> BTreeSet<u32> {
    let windows = VisibleWindowIndex::snapshot();
    targets
        .iter()
        .filter_map(|(id, path)| windows.matches_lowercase(path).then_some(*id))
        .collect()
}

impl DockApp {
    pub(super) fn rebuild_running_targets(&mut self) {
        let targets: Targets = self
            .config
            .items
            .iter()
            .filter(|item| {
                item.kind == ItemKind::Application && !item.target_path.trim().is_empty()
            })
            .map(|item| (item.id, item.target_path.trim().to_ascii_lowercase()))
            .collect();
        if targets.is_empty() {
            self.running_scan = None;
            self.apply_running(BTreeSet::new());
            return;
        }
        let scanner = self
            .running_scan
            .get_or_insert_with(|| RunningScan::new(self.hwnd.0 as isize));
        scanner.shared.lock_recover().replace(targets);
        self.refresh_running();
    }

    pub(super) fn refresh_running(&mut self) {
        if let Some(scanner) = &self.running_scan
            && let Err(TrySendError::Disconnected(_)) = scanner.wake.try_send(())
        {
            let targets = Arc::clone(&scanner.shared.lock_recover().targets);
            self.apply_running(scan(&targets));
        }
    }

    pub(crate) fn on_running_ready(&mut self) {
        let result = self
            .running_scan
            .as_ref()
            .and_then(|s| s.shared.lock_recover().ready.take());
        if let Some(running) = result {
            self.apply_running(running);
        }
    }

    fn apply_running(&mut self, running: BTreeSet<u32>) {
        // An already-running application may have started a second launch
        // while the scan was in flight. Confirm it even if its dot is unchanged.
        for &id in &running {
            self.motion.window_detected(id);
        }
        for item in &self.config.items {
            if item.kind == ItemKind::Application && !running.contains(&item.id) {
                self.motion.window_closed(item.id);
            }
        }
        if self.state.running != running {
            self.state.running = running;
            self.animate_background();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_result_reuses_wake_and_replaced_targets_reject_late_results() {
        let mut mailbox = Mailbox::default();
        let old: Targets = Arc::from([(1, "old.exe".into())]);
        mailbox.replace(Arc::clone(&old));
        assert!(mailbox.publish(&old, BTreeSet::from([1])));
        assert!(!mailbox.publish(&old, BTreeSet::new()));
        assert_eq!(mailbox.ready, Some(BTreeSet::new()));
        mailbox.replace(Arc::from([(1, "new.exe".into())]));
        assert!(!mailbox.publish(&old, BTreeSet::from([1])));
        assert!(mailbox.ready.is_none());
    }
}
