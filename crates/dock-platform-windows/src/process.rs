//! Win32 process and elevation helpers.

use std::{
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
};
use windows::Win32::Foundation::{CloseHandle, ERROR_NOT_FOUND, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY, TokenPrimary,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessWithTokenW, GetExitCodeProcess,
    INFINITE, LOGON_WITH_PROFILE, OpenProcess, OpenProcessToken, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetShellWindow, GetWindowThreadProcessId, SW_HIDE, SW_SHOWNORMAL,
};
use windows::core::{PCWSTR, PWSTR, w};

/// Runs a fixed executable through UAC, then returns its exit code.
/// `arguments` is an already encoded Windows command line without argv[0].
pub fn run_elevated(exe: &Path, arguments: &str) -> windows::core::Result<u32> {
    let directory = exe.parent().map(|parent| {
        parent
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    });
    let exe: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let arguments = crate::wide(arguments);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        lpDirectory: directory
            .as_ref()
            .map_or(PCWSTR::null(), |directory| PCWSTR(directory.as_ptr())),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info)?;
    }
    let process = OwnedHandle(info.hProcess);
    if process.0.is_invalid() {
        return Err(windows::core::Error::from_hresult(
            windows::core::HRESULT::from_win32(windows::Win32::Foundation::ERROR_INVALID_HANDLE.0),
        ));
    }
    if unsafe { WaitForSingleObject(process.0, INFINITE) } != WAIT_OBJECT_0 {
        return Err(windows::core::Error::from_thread());
    }
    let mut code = 0;
    unsafe {
        GetExitCodeProcess(process.0, &mut code)?;
    }
    Ok(code)
}

/// Starts a UAC-elevated worker without waiting for it to finish.
pub fn spawn_elevated_detached(exe: &Path, arguments: &str) -> windows::core::Result<()> {
    let directory = exe.parent().map(|parent| {
        parent
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    });
    let exe: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let arguments = crate::wide(arguments);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        lpDirectory: directory
            .as_ref()
            .map_or(PCWSTR::null(), |directory| PCWSTR(directory.as_ptr())),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info)?;
    }
    if !info.hProcess.is_invalid() {
        unsafe {
            let _ = CloseHandle(info.hProcess);
        }
    }
    Ok(())
}

/// Encodes one argument according to the Windows command-line quoting rules.
pub fn quote_argument(argument: &str) -> String {
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                quoted.push(character);
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

/// Whether a UAC prompt was dismissed.
pub fn elevation_canceled(error: &windows::core::Error) -> bool {
    error.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult()
}

/// Launches `exe` in `working_dir` without Administrator privileges.
///
/// When the caller is already unelevated, spawns directly. When the caller is
/// elevated, duplicates the desktop shell's standard-user primary token and
/// starts the child with `CreateProcessWithTokenW` so it never inherits Admin
/// privileges (falling back to a direct spawn only if built-in Admin Approval
/// Mode is disabled and no separated token exists).
pub fn spawn_unelevated(exe: &Path, working_dir: &Path) -> windows::core::Result<()> {
    if !crate::system::is_elevated() {
        return spawn_direct(exe, working_dir);
    }
    match spawn_via_shell_token(exe, working_dir) {
        Ok(()) => Ok(()),
        Err(error) => {
            if crate::system::is_builtin_admin_without_approval() {
                tracing::warn!(%error, "no unelevated desktop shell token; falling back to direct spawn");
                spawn_direct(exe, working_dir)
            } else {
                Err(error)
            }
        }
    }
}

fn spawn_direct(exe: &Path, working_dir: &Path) -> windows::core::Result<()> {
    Command::new(exe)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map(|_| ())
        .map_err(windows::core::Error::from)
}

fn spawn_via_shell_token(exe: &Path, working_dir: &Path) -> windows::core::Result<()> {
    let shell_hwnd = unsafe { GetShellWindow() };
    if shell_hwnd.0.is_null() {
        return Err(windows::core::Error::from(ERROR_NOT_FOUND));
    }
    let mut shell_pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(shell_hwnd, Some(&mut shell_pid));
    }
    if shell_pid == 0 {
        return Err(windows::core::Error::from(ERROR_NOT_FOUND));
    }
    let shell_process =
        OwnedHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, shell_pid)? });
    let mut raw_shell_token = HANDLE::default();
    unsafe {
        OpenProcessToken(shell_process.0, TOKEN_DUPLICATE, &mut raw_shell_token)?;
    }
    let shell_token = OwnedHandle(raw_shell_token);
    let mut raw_primary_token = HANDLE::default();
    unsafe {
        DuplicateTokenEx(
            shell_token.0,
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut raw_primary_token,
        )?;
    }
    let primary_token = OwnedHandle(raw_primary_token);
    let mut env_block = std::ptr::null_mut();
    let has_env =
        unsafe { CreateEnvironmentBlock(&mut env_block, Some(primary_token.0), false).is_ok() };
    let _env_guard = has_env.then_some(OwnedEnvironment(env_block));

    let exe_wide: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let cmd_str = format!("\"{}\"", exe.display());
    let mut cmd_wide: Vec<u16> = cmd_str.encode_utf16().chain([0]).collect();
    let dir_wide: Vec<u16> = working_dir.as_os_str().encode_wide().chain([0]).collect();

    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: SW_SHOWNORMAL.0 as u16,
        ..Default::default()
    };
    let mut proc_info = PROCESS_INFORMATION::default();
    let creation_flags = CREATE_NO_WINDOW
        | if has_env {
            CREATE_UNICODE_ENVIRONMENT
        } else {
            Default::default()
        };
    unsafe {
        CreateProcessWithTokenW(
            primary_token.0,
            LOGON_WITH_PROFILE,
            PCWSTR::from_raw(exe_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            creation_flags,
            has_env.then_some(env_block.cast_const()),
            PCWSTR::from_raw(dir_wide.as_ptr()),
            &startup,
            &mut proc_info,
        )?;
        let _ = CloseHandle(proc_info.hThread);
        let _ = CloseHandle(proc_info.hProcess);
    }
    Ok(())
}

struct OwnedEnvironment(*mut std::ffi::c_void);

impl Drop for OwnedEnvironment {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyEnvironmentBlock(self.0.cast_const());
        }
    }
}

pub(crate) struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
