//! Blocking WinRT async helpers for short-lived background threads.

use std::sync::{Arc, Condvar, Mutex};
use std::{io, thread, time::Duration};

use windows::Win32::Foundation::E_ABORT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{Error, RuntimeType};
use windows_future::{
    AsyncOperationCompletedHandler, AsyncOperationWithProgressCompletedHandler, AsyncStatus,
    IAsyncOperation, IAsyncOperationWithProgress,
};

/// Runs WinRT work on a short-lived MTA thread so an STA UI thread never
/// blocks on async completion.
pub fn block_on_mta<T: Send + 'static>(
    work: impl FnOnce() -> windows::core::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::Builder::new()
        .name("glide-winrt".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let result = if hr.is_ok() {
                let outcome = work();
                unsafe { CoUninitialize() };
                outcome
            } else {
                Err(Error::from_hresult(hr))
            };
            let _ = tx.send(result);
        })
        .map_err(io::Error::other)?;
    rx.recv()
        .map_err(io::Error::other)?
        .map_err(io::Error::other)
}

/// Blocks the calling (background) thread until the operation completes.
pub fn await_operation<T: RuntimeType + 'static>(
    operation: &IAsyncOperation<T>,
) -> windows::core::Result<T> {
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let done = Arc::clone(&signal);
    let handler = AsyncOperationCompletedHandler::new(move |_, _| {
        let (lock, cvar) = &*done;
        let mut completed = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *completed = true;
        cvar.notify_all();
        Ok(())
    });
    if operation.SetCompleted(&handler).is_ok() {
        wait_for_completion(&signal, || operation.Status());
    }
    loop {
        match operation.Status()? {
            AsyncStatus::Completed => return operation.GetResults(),
            AsyncStatus::Error => return Err(Error::from_hresult(operation.ErrorCode()?)),
            AsyncStatus::Canceled => return Err(Error::new(E_ABORT, "WinRT operation canceled")),
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Blocks the calling (background) thread until the operation completes.
pub fn await_operation_with_progress<T: RuntimeType + 'static, P: RuntimeType + 'static>(
    operation: &IAsyncOperationWithProgress<T, P>,
) -> windows::core::Result<T> {
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let done = Arc::clone(&signal);
    let handler = AsyncOperationWithProgressCompletedHandler::new(move |_, _| {
        let (lock, cvar) = &*done;
        let mut completed = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *completed = true;
        cvar.notify_all();
        Ok(())
    });
    if operation.SetCompleted(&handler).is_ok() {
        wait_for_completion(&signal, || operation.Status());
    }
    loop {
        match operation.Status()? {
            AsyncStatus::Completed => return operation.GetResults(),
            AsyncStatus::Error => return Err(Error::from_hresult(operation.ErrorCode()?)),
            AsyncStatus::Canceled => return Err(Error::new(E_ABORT, "WinRT operation canceled")),
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn wait_for_completion(
    signal: &(Mutex<bool>, Condvar),
    status: impl Fn() -> windows::core::Result<AsyncStatus>,
) {
    let (lock, cvar) = signal;
    let mut completed = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !*completed {
        if !matches!(status(), Ok(AsyncStatus::Started)) {
            break;
        }
        completed = cvar
            .wait(completed)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}
