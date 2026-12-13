//! Recycle Bin integration: send-to-bin on drop, empty from the context menu,
//! and live full/empty state for the pinned bin icon.
//!
//! All shell calls run on a dedicated STA worker so the Dock message loop never
//! blocks on a delete of many files or on the empty confirmation dialog.

use std::cell::Cell;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHERB_NOPROGRESSUI,
    SHERB_NOSOUND, SHEmptyRecycleBinW, SHFILEOPSTRUCTW, SHFileOperationW, SHQUERYRBINFO,
    SHQueryRecycleBinW,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{BOOL, PCWSTR};

use crate::com::ComGuard;

/// Posted to the dock window when a recycle job finishes.
pub const WM_APP_RECYCLE_RESULT: u32 = WM_APP + 14;

/// Live contents of the Recycle Bin across all drives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecycleBinState {
    /// Number of items currently in the bin.
    pub item_count: u64,
    /// Total byte size of the bin contents.
    pub total_bytes: u64,
}

/// Work submitted to the recycle worker.
#[derive(Debug, Clone)]
pub enum RecycleJob {
    /// Send these paths to the Recycle Bin (recoverable).
    Delete(Vec<String>),
    /// Empty the bin; the shell shows its own confirmation.
    Empty,
    /// Only re-read the bin contents.
    Query,
}

/// Which operation a report describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecycleAction {
    /// Files were sent to the bin.
    Deleted,
    /// The bin was emptied.
    Emptied,
    /// A periodic state poll.
    Queried,
}

/// Result of a recycle job, plus the bin state observed afterwards.
#[derive(Debug, Clone)]
pub struct RecycleReport {
    /// The operation that ran.
    pub action: RecycleAction,
    /// Files sent to the bin (`Deleted` only).
    pub affected: usize,
    /// Failure description, when the operation did not complete.
    pub error: Option<String>,
    /// Bin contents after the operation, when readable.
    pub state: Option<RecycleBinState>,
}

/// Background recycle worker.
pub struct RecycleService {
    sender: Sender<RecycleJob>,
    receiver: Receiver<RecycleReport>,
    query_pending: Cell<bool>,
}

impl RecycleService {
    /// Spawns the worker. `hwnd` is only used to wake the UI thread.
    #[must_use]
    pub fn spawn(hwnd: HWND) -> Self {
        let (request_sender, request_receiver) = mpsc::channel::<RecycleJob>();
        let (result_sender, result_receiver) = mpsc::channel::<RecycleReport>();
        let hwnd_value = hwnd.0 as isize;
        let spawn_result = thread::Builder::new()
            .name("glide-dock-recycle".to_string())
            .spawn(move || {
                let mut com: Option<ComGuard> = None;
                while let Ok(job) = request_receiver.recv() {
                    let _ = com.get_or_insert_with(ComGuard::sta);
                    let report = run_job(&job);
                    let _ = result_sender.send(report);
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_value as *mut _)),
                            WM_APP_RECYCLE_RESULT,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
        if let Err(error) = spawn_result {
            tracing::error!(%error, "failed to spawn recycle worker");
        }
        Self {
            sender: request_sender,
            receiver: result_receiver,
            query_pending: Cell::new(false),
        }
    }

    /// Queues a job. Results arrive through [`WM_APP_RECYCLE_RESULT`].
    pub fn request(&self, job: RecycleJob) {
        let query = matches!(job, RecycleJob::Query);
        if query && self.query_pending.get() {
            return;
        }
        if self.sender.send(job).is_ok() && query {
            self.query_pending.set(true);
        }
    }

    /// Drains completed jobs.
    #[must_use]
    pub fn drain(&self) -> Vec<RecycleReport> {
        let reports: Vec<_> = self.receiver.try_iter().collect();
        if reports.iter().any(|r| r.action == RecycleAction::Queried) {
            self.query_pending.set(false);
        }
        reports
    }
}

fn run_job(job: &RecycleJob) -> RecycleReport {
    let (action, affected, error) = match job {
        RecycleJob::Delete(paths) => match send_to_recycle_bin(paths) {
            Ok(count) => (RecycleAction::Deleted, count, None),
            Err(error) => (RecycleAction::Deleted, 0, Some(error)),
        },
        RecycleJob::Empty => match empty_recycle_bin() {
            Ok(()) => (RecycleAction::Emptied, 0, None),
            Err(error) => (RecycleAction::Emptied, 0, Some(error)),
        },
        RecycleJob::Query => (RecycleAction::Queried, 0, None),
    };
    RecycleReport {
        action,
        affected,
        error,
        state: query_recycle_bin(),
    }
}

/// Reads the bin contents across all drives. A local metadata query, cheap
/// enough to poll.
#[must_use]
pub fn query_recycle_bin() -> Option<RecycleBinState> {
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.ok()?;
    Some(RecycleBinState {
        item_count: info.i64NumItems.max(0) as u64,
        total_bytes: info.i64Size.max(0) as u64,
    })
}

/// Sends paths to the Recycle Bin via `SHFileOperationW` with `FOF_ALLOWUNDO`.
///
/// No confirmation dialog: dropping onto the bin is an explicit gesture and the
/// result stays recoverable from the bin itself.
pub fn send_to_recycle_bin(paths: &[String]) -> Result<usize, String> {
    let mut from: Vec<u16> = Vec::new();
    let mut count = 0usize;
    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            continue;
        }
        from.extend(trimmed.encode_utf16());
        from.push(0);
        count += 1;
    }
    if count == 0 {
        return Ok(0);
    }
    from.push(0); // double-null terminator required by SHFileOperationW

    let mut operation = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR::from_raw(from.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0) as u16,
        fAnyOperationsAborted: BOOL::default(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 {
        return Err(format!("送入回收站失败，错误码 {code}"));
    }
    if operation.fAnyOperationsAborted.as_bool() {
        return Err("送入回收站被取消".to_string());
    }
    Ok(count)
}

/// Empties the bin. The shell's own confirmation is kept (no
/// `SHERB_NOCONFIRMATION`) because emptying is irreversible.
pub fn empty_recycle_bin() -> Result<(), String> {
    unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOPROGRESSUI | SHERB_NOSOUND) }
        .map_err(|error| format!("清空回收站失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_recycle_bin_returns_a_consistent_state() {
        let _com = ComGuard::sta();
        let Some(state) = query_recycle_bin() else {
            return;
        };
        // An empty bin must report zero items and zero bytes together.
        assert_eq!(state.item_count == 0, state.total_bytes == 0);
    }

    #[test]
    fn send_to_recycle_bin_ignores_empty_input() {
        let _com = ComGuard::sta();
        assert_eq!(send_to_recycle_bin(&[]).expect("empty list"), 0);
        assert_eq!(
            send_to_recycle_bin(&["   ".to_string(), String::new()]).expect("blank paths"),
            0
        );
    }
}

#[test]
fn poll_coalesces_only_queries_until_the_result_is_drained() {
    let (sender, jobs) = mpsc::channel();
    let (results, receiver) = mpsc::channel();
    let service = RecycleService {
        sender,
        receiver,
        query_pending: Cell::new(false),
    };
    service.request(RecycleJob::Query);
    service.request(RecycleJob::Query);
    service.request(RecycleJob::Empty);
    assert!(matches!(jobs.try_recv(), Ok(RecycleJob::Query)));
    assert!(matches!(jobs.try_recv(), Ok(RecycleJob::Empty)));
    assert!(jobs.try_recv().is_err());
    results
        .send(RecycleReport {
            action: RecycleAction::Queried,
            affected: 0,
            error: None,
            state: None,
        })
        .expect("deliver");
    assert_eq!(service.drain().len(), 1);
    service.request(RecycleJob::Query);
    assert!(matches!(jobs.try_recv(), Ok(RecycleJob::Query)));
}
