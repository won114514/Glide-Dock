//! `WM_COPYDATA` IPC bridge, command coalescing, and parent Dock watchdog.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dock_core::LockRecover;
use dock_core::settings_ipc::{
    COPYDATA_UI_MAGIC, DockToUiEventFrame, MAX_COPYDATA_BYTES, SettingsCommand,
    SettingsCommandFrame,
};
use dock_platform_windows::{
    copydata_payload, create_message_window, is_window, register_class, send_copydata_from,
    window_process_id,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, MSG, PostMessageW,
    PostQuitMessage, SetTimer, TranslateMessage, WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_TIMER,
};

const UI_IPC_CLASS: &str = "Glide-Dock.SettingsIpc";
const TIMER_WATCH_DOCK: usize = 1;
const WATCH_DOCK_MS: u32 = 500;
const APPLY_COALESCE_WINDOW: Duration = Duration::from_millis(16);

// When the Dock initiated shutdown it is waiting for us to exit and
// cannot receive synchronous WM_COPYDATA replies.
static DOCK_CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static IPC_OWNER_HWND: OnceLock<isize> = OnceLock::new();
static IPC_CLOSE_PENDING: OnceLock<Arc<Mutex<Option<isize>>>> = OnceLock::new();
static IPC_SESSION_TOKEN: OnceLock<String> = OnceLock::new();
static EVENTS: OnceLock<async_channel::Sender<dock_core::settings_ipc::DockToUiEvent>> =
    OnceLock::new();

/// The listener lives on its own Win32 thread. Never enter a GPUI entity from WndProc.
pub(crate) fn event_stream() -> async_channel::Receiver<dock_core::settings_ipc::DockToUiEvent> {
    let (tx, rx) = async_channel::unbounded();
    let _ = EVENTS.set(tx);
    rx
}

pub(crate) fn init_ipc_globals(dock_hwnd: isize, session_token: String) {
    let _ = IPC_OWNER_HWND.set(dock_hwnd);
    let _ = IPC_CLOSE_PENDING.set(Arc::new(Mutex::new(None)));
    let _ = IPC_SESSION_TOKEN.set(session_token);
}

fn close_ipc_window() {
    if let Some(slot) = IPC_CLOSE_PENDING.get()
        && let Some(raw_hwnd) = *slot.lock_recover()
    {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw_hwnd as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Sends one command synchronously from the IPC window, blocking until the Dock
/// processes it (or times out). Used for terminal commands such as `QuitDock`
/// where the process must not exit before the message is actually transmitted —
/// the async coalescing sender thread could otherwise be killed mid-send.
pub(crate) fn send_command_blocking(command: SettingsCommand) -> bool {
    let Some(&dock_raw) = IPC_OWNER_HWND.get() else {
        return false;
    };
    let Some(slot) = IPC_CLOSE_PENDING.get() else {
        return false;
    };
    let Some(sender_raw) = *slot.lock_recover() else {
        return false;
    };
    let frame = SettingsCommandFrame {
        token: IPC_SESSION_TOKEN.get().cloned().unwrap_or_default(),
        command,
    };
    let Ok(payload) = serde_json::to_vec(&frame) else {
        return false;
    };
    send_copydata_from(
        HWND(sender_raw as *mut _),
        HWND(dock_raw as *mut _),
        COPYDATA_UI_MAGIC,
        &payload,
    )
    .is_ok()
}

pub(crate) struct IpcThreads {
    commands: Sender<SettingsCommand>,
    sender: Option<JoinHandle<()>>,
    listener: Option<JoinHandle<()>>,
}

impl Drop for IpcThreads {
    /// UiClosed is the final queue entry. The Dock validates the sender HWND
    /// for every command, including the last coalesced Apply and UiClosed.
    fn drop(&mut self) {
        let _ = self.commands.send(SettingsCommand::UiClosed);
        if let Some(handle) = self.sender.take() {
            let _ = handle.join();
        }
        close_ipc_window();
        if let Some(handle) = self.listener.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn spawn_ipc_threads(dock_hwnd: isize) -> (Sender<SettingsCommand>, IpcThreads) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<SettingsCommand>();
    let (ipc_hwnd_tx, ipc_hwnd_rx) = mpsc::sync_channel::<isize>(1);

    // Off-thread WM_COPYDATA sender so rapid slider drags never block or deadlock UI rendering.
    // Consecutive `Apply` commands are coalesced: only the newest slider state matters.
    let sender = std::thread::spawn(move || run_command_sender(dock_hwnd, cmd_rx, ipc_hwnd_rx));

    // Dedicated message-only IPC listener receiving live updates from glide-dock.exe.
    let listener = std::thread::spawn(move || run_ipc_listener(ipc_hwnd_tx));

    (
        cmd_tx.clone(),
        IpcThreads {
            commands: cmd_tx,
            sender: Some(sender),
            listener: Some(listener),
        },
    )
}

fn run_command_sender(
    dock_hwnd: isize,
    cmd_rx: Receiver<SettingsCommand>,
    ipc_hwnd_rx: mpsc::Receiver<isize>,
) {
    let Ok(sender_raw) = ipc_hwnd_rx.recv() else {
        return;
    };
    let sender = HWND(sender_raw as *mut _);
    let target = HWND(dock_hwnd as *mut _);
    // Register first even when the user closes the UI during initialization.
    let mut carried = Some(SettingsCommand::RegisterUiWindow(sender_raw));
    loop {
        let command = match carried.take() {
            Some(command) => command,
            None => match cmd_rx.recv() {
                Ok(command) => command,
                Err(_) => break,
            },
        };
        let (mut command, mut next) = coalesce_apply(command, || cmd_rx.try_recv().ok());
        // Hold rapid `Apply` bursts briefly (~1 frame) so slider drags send one
        // coalesced update instead of flooding WM_COPYDATA and relayouts.
        if next.is_none()
            && let SettingsCommand::Apply(ref mut latest) = command
        {
            let deadline = Instant::now() + APPLY_COALESCE_WINDOW;
            while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                if remaining.is_zero() {
                    break;
                }
                match cmd_rx.recv_timeout(remaining) {
                    Ok(SettingsCommand::Apply(newer)) => *latest = newer,
                    Ok(other) => {
                        next = Some(other);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        carried = next;
        let terminal = matches!(command, SettingsCommand::UiClosed);
        if DOCK_CLOSING.load(std::sync::atomic::Ordering::Acquire)
            || !is_window(target)
            || !is_window(sender)
        {
            break;
        }
        let frame = SettingsCommandFrame {
            token: IPC_SESSION_TOKEN.get().cloned().unwrap_or_default(),
            command,
        };
        if let Ok(payload) = serde_json::to_vec(&frame) {
            let _ = send_copydata_from(sender, target, COPYDATA_UI_MAGIC, &payload);
        }
        if terminal {
            break;
        }
    }
}

/// Merges a run of consecutive `Apply` commands into the newest one.
///
/// Returns the command to send now plus the first non-`Apply` command read
/// while looking ahead, which must be sent next so ordering is preserved.
fn coalesce_apply(
    first: SettingsCommand,
    mut next: impl FnMut() -> Option<SettingsCommand>,
) -> (SettingsCommand, Option<SettingsCommand>) {
    let mut latest = match first {
        SettingsCommand::Apply(values) => values,
        other => return (other, None),
    };
    loop {
        match next() {
            Some(SettingsCommand::Apply(newer)) => latest = newer,
            Some(other) => return (SettingsCommand::Apply(latest), Some(other)),
            None => return (SettingsCommand::Apply(latest), None),
        }
    }
}

unsafe extern "system" fn ipc_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            let from_dock = IPC_OWNER_HWND.get().is_some_and(|&dock_raw| {
                let Some(sender_pid) = window_process_id(HWND(wparam.0 as *mut _)) else {
                    return false;
                };
                window_process_id(HWND(dock_raw as *mut _)) == Some(sender_pid)
            });
            if from_dock
                && let Some(bytes) =
                    unsafe { copydata_payload(lparam, COPYDATA_UI_MAGIC, MAX_COPYDATA_BYTES) }
                && let Ok(frame) = serde_json::from_slice::<DockToUiEventFrame>(&bytes)
                && IPC_SESSION_TOKEN
                    .get()
                    .is_some_and(|token| !token.is_empty() && frame.token == *token)
            {
                if matches!(frame.event, dock_core::settings_ipc::DockToUiEvent::CloseUi) {
                    DOCK_CLOSING.store(true, std::sync::atomic::Ordering::Release);
                }
                if let Some(events) = EVENTS.get() {
                    let _ = events.try_send(frame.event);
                }
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_WATCH_DOCK
                && let Some(&dock_raw) = IPC_OWNER_HWND.get()
                && dock_raw != 0
                && !is_window(HWND(dock_raw as *mut _))
            {
                DOCK_CLOSING.store(true, std::sync::atomic::Ordering::Release);
                if let Some(events) = EVENTS.get() {
                    let _ = events.try_send(dock_core::settings_ipc::DockToUiEvent::CloseUi);
                }
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_WATCH_DOCK);
                    PostQuitMessage(0);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_WATCH_DOCK);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(slot) = IPC_CLOSE_PENDING.get() {
                *slot.lock_recover() = None;
            }
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_ipc_listener(ready_tx: mpsc::SyncSender<isize>) {
    let Ok(instance) = register_class(UI_IPC_CLASS, Some(ipc_wndproc)) else {
        return;
    };
    let Ok(ipc_hwnd) = create_message_window(instance, UI_IPC_CLASS, "Glide-Dock Settings IPC")
    else {
        return;
    };
    if let Some(slot) = IPC_CLOSE_PENDING.get() {
        *slot.lock_recover() = Some(ipc_hwnd.0 as isize);
    }
    let _ = ready_tx.send(ipc_hwnd.0 as isize);
    unsafe {
        let _ = SetTimer(Some(ipc_hwnd), TIMER_WATCH_DOCK, WATCH_DOCK_MS, None);
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod coalesce_tests {
    use dock_core::settings_ipc::SettingsValues;

    use super::*;

    fn apply(size: f32) -> SettingsCommand {
        let mut values = SettingsValues::default();
        values.appearance.icon_size = size;
        SettingsCommand::Apply(Box::new(values))
    }

    fn icon_size(command: &SettingsCommand) -> f32 {
        match command {
            SettingsCommand::Apply(values) => values.appearance.icon_size,
            _ => panic!("expected Apply"),
        }
    }

    #[test]
    fn immediate_shutdown_drains_apply_before_destroying_the_sender() {
        static RECEIVED: Mutex<Vec<(&str, bool)>> = Mutex::new(Vec::new());
        unsafe extern "system" fn host(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if msg == WM_COPYDATA {
                let valid = window_process_id(HWND(w.0 as *mut _)) == Some(std::process::id());
                if let Some(bytes) =
                    unsafe { copydata_payload(l, COPYDATA_UI_MAGIC, MAX_COPYDATA_BYTES) }
                    && let Ok(frame) = serde_json::from_slice::<SettingsCommandFrame>(&bytes)
                {
                    let command = match frame.command {
                        SettingsCommand::RegisterUiWindow(_) => "register",
                        SettingsCommand::Apply(_) => "apply",
                        SettingsCommand::UiClosed => "closed",
                        _ => "other",
                    };
                    RECEIVED.lock_recover().push((command, valid));
                }
                return LRESULT(1);
            }
            if msg == WM_CLOSE {
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }

        let (tx, rx) = mpsc::channel();
        let dock = std::thread::spawn(move || {
            let class = "GlideDock.TestSettingsHost";
            let instance = register_class(class, Some(host)).unwrap();
            let hwnd = create_message_window(instance, class, "Test").unwrap();
            tx.send(hwnd.0 as isize).unwrap();
            unsafe {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                }
                DestroyWindow(hwnd).unwrap();
            }
        });
        let raw = rx.recv().unwrap();
        init_ipc_globals(raw, "test".into());
        let (commands, threads) = spawn_ipc_threads(raw);
        commands.send(apply(64.0)).unwrap();
        drop(threads);
        unsafe {
            PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
        }
        dock.join().unwrap();
        assert_eq!(
            *RECEIVED.lock_recover(),
            [("register", true), ("apply", true), ("closed", true)]
        );
    }

    #[test]
    fn consecutive_applies_collapse_to_the_newest() {
        let mut queue = vec![apply(60.0), apply(70.0)].into_iter();
        let (sent, carried) = coalesce_apply(apply(50.0), || queue.next());
        assert!((icon_size(&sent) - 70.0).abs() < f32::EPSILON);
        assert!(carried.is_none());
    }

    #[test]
    fn other_commands_keep_their_order() {
        let mut queue = vec![apply(60.0), SettingsCommand::Reload, apply(80.0)].into_iter();
        let (sent, carried) = coalesce_apply(apply(50.0), || queue.next());
        assert!((icon_size(&sent) - 60.0).abs() < f32::EPSILON);
        assert!(matches!(carried, Some(SettingsCommand::Reload)));
        // The Apply behind the Reload is still queued for the next round.
        assert!((icon_size(&queue.next().expect("queued apply")) - 80.0).abs() < f32::EPSILON);
    }

    #[test]
    fn non_apply_commands_pass_through_untouched() {
        let (sent, carried) =
            coalesce_apply(SettingsCommand::Reset, || panic!("must not look ahead"));
        assert!(matches!(sent, SettingsCommand::Reset));
        assert!(carried.is_none());
    }
}
