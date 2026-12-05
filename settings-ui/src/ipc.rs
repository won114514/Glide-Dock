//! `WM_COPYDATA` IPC bridge, command coalescing, and parent Dock watchdog.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use dock_core::LockRecover;
use dock_core::settings_ipc::{
    COPYDATA_UI_MAGIC, DockToUiEvent, MAX_COPYDATA_BYTES, SettingsCommand,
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

static IPC_OWNER_HWND: OnceLock<isize> = OnceLock::new();
static IPC_CLOSE_PENDING: OnceLock<Arc<Mutex<Option<isize>>>> = OnceLock::new();

pub(crate) fn init_ipc_globals(dock_hwnd: isize) {
    let _ = IPC_OWNER_HWND.set(dock_hwnd);
    let _ = IPC_CLOSE_PENDING.set(Arc::new(Mutex::new(None)));
}

pub(crate) fn close_ipc_window() {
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

pub(crate) fn spawn_ipc_threads(dock_hwnd: isize) -> Sender<SettingsCommand> {
    let (cmd_tx, cmd_rx) = mpsc::channel::<SettingsCommand>();
    let (ipc_hwnd_tx, ipc_hwnd_rx) = mpsc::sync_channel::<isize>(1);

    // Off-thread WM_COPYDATA sender so rapid slider drags never block or deadlock UI rendering.
    // Consecutive `Apply` commands are coalesced: only the newest slider state matters.
    std::thread::spawn(move || run_command_sender(dock_hwnd, cmd_rx, ipc_hwnd_rx));

    // Dedicated message-only IPC listener receiving live updates from glide-dock.exe.
    let listener_commands = cmd_tx.clone();
    std::thread::spawn(move || run_ipc_listener(dock_hwnd, listener_commands, ipc_hwnd_tx));

    cmd_tx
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
    let mut carried: Option<SettingsCommand> = None;
    loop {
        let command = match carried.take() {
            Some(command) => command,
            None => match cmd_rx.recv() {
                Ok(command) => command,
                Err(_) => break,
            },
        };
        let (command, next) = coalesce_apply(command, || cmd_rx.try_recv().ok());
        carried = next;
        let Ok(payload) = serde_json::to_vec(&command) else {
            continue;
        };
        let _ = send_copydata_from(sender, target, COPYDATA_UI_MAGIC, &payload);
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
                && let Ok(event) = serde_json::from_slice::<DockToUiEvent>(&bytes)
            {
                let _ = slint::invoke_from_event_loop(move || crate::handle_dock_event(event));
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
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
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
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_ipc_listener(
    dock_hwnd: isize,
    commands: Sender<SettingsCommand>,
    ready_tx: mpsc::SyncSender<isize>,
) {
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
    let _ = commands.send(SettingsCommand::RegisterUiWindow(ipc_hwnd.0 as isize));

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = dock_hwnd;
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
