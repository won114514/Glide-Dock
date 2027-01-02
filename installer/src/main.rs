#![cfg_attr(not(test), windows_subsystem = "windows")]

mod elevation;
mod engine;
mod native;
#[cfg(not(glide_uninstaller))]
mod version;

use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dock_platform_windows::startup;
use elevation::{create_uninstall_copy, remove_worker_copy};
#[cfg(not(glide_uninstaller))]
use engine::InstallOptions;
use engine::{InstallRecord, InstallScope};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HWND;

const WORKER_FLAG: &str = "--glide-worker";
const UNINSTALL_ONLY: bool = cfg!(glide_uninstaller);
const PRODUCT_TITLE: &str = if UNINSTALL_ONLY {
    "Glide-Dock 卸载程序"
} else {
    "Glide-Dock 安装程序"
};

struct Session {
    mode: &'static str,
    auto_update: bool,
    existing: Option<InstallRecord>,
    operation: Mutex<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
struct OperationStatus {
    percent: u8,
    message: String,
    phase: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args
        .first()
        .is_some_and(|arg| arg == elevation::STARTUP_WORKER_FLAG)
    {
        std::process::exit(elevation::run_startup_worker(&args));
    }
    if args.first().is_some_and(|arg| arg == WORKER_FLAG) {
        std::process::exit(run_worker(&args));
    }

    if dock_platform_windows::is_low_integrity() {
        show_startup_error(
            "安装程序当前运行在 Windows 低完整性环境中，无法访问安装所需的数据。\n\n请将安装程序复制到桌面或“下载”文件夹后，再双击运行。",
        );
        std::process::exit(1);
    }

    let existing = engine::find_install();
    let mode = match initial_mode(UNINSTALL_ONLY, &args, existing.is_some()) {
        Ok(mode) => mode,
        Err(message) => {
            dock_platform_windows::show_message(HWND::default(), PRODUCT_TITLE, message, false);
            return;
        }
    };
    if mode == "uninstall"
        && let Some(record) = &existing
    {
        let prepare = std::env::current_exe().and_then(|source| {
            let directory = elevation::uninstall_working_directory(
                &source,
                &record.install_directory,
                &std::env::temp_dir(),
            )?;
            std::env::set_current_dir(directory)
        });
        if let Err(error) = prepare {
            show_startup_error(&format!("无法切换卸载工作目录：{error}"));
            return;
        }
    }
    if mode == "uninstall"
        && existing
            .as_ref()
            .is_some_and(|record| executable_is_inside(&record.install_directory))
    {
        match run_from_temporary_copy(&args) {
            Ok(()) => return,
            Err(error) => {
                show_startup_error(&error.to_string());
                return;
            }
        }
    }
    #[cfg(not(glide_uninstaller))]
    if mode != "uninstall"
        && existing
            .as_ref()
            .is_some_and(|record| executable_is_inside(&record.install_directory))
    {
        show_startup_error(
            "请将新版安装包移到“下载”文件夹或临时目录后运行，不能从正在更新的安装目录内部执行更新。",
        );
        return;
    }
    let session = Session {
        mode,
        auto_update: args.iter().any(|arg| arg == "--auto-update"),
        existing,
        operation: Mutex::new(None),
    };
    if let Err(error) = native::run(session) {
        show_startup_error(&error);
    }
}

fn show_startup_error(detail: &str) {
    let message = format!("{PRODUCT_TITLE}未能启动。\n\n{detail}");
    eprintln!("{message}");
    dock_platform_windows::show_message(HWND::default(), PRODUCT_TITLE, &message, true);
}

fn initial_mode(
    uninstall_only: bool,
    args: &[String],
    installed: bool,
) -> Result<&'static str, &'static str> {
    let auto_update = args.iter().any(|arg| arg == "--auto-update");
    if auto_update && (uninstall_only || !installed || args.iter().any(|arg| arg == "--uninstall"))
    {
        return Err("自动更新参数只适用于已安装 Glide-Dock 的安装程序。请手动运行安装程序。");
    }
    if uninstall_only && args.iter().any(|arg| arg == "--update") {
        return Err("这是 Glide-Dock 卸载程序，更新请运行下载的新版安装包。");
    }
    if uninstall_only || args.iter().any(|arg| arg == "--uninstall") {
        return if installed {
            Ok("uninstall")
        } else {
            Err("没有找到已注册的安装。")
        };
    }
    Ok(if installed { "update" } else { "install" })
}

fn executable_is_inside(directory: &Path) -> bool {
    std::env::current_exe().is_ok_and(|source| elevation::is_inside(&source, directory))
}

fn run_from_temporary_copy(args: &[String]) -> io::Result<()> {
    let copy = create_uninstall_copy(&std::env::current_exe()?, &std::env::temp_dir())?;
    let mut command = Command::new(&copy);
    command
        .args(args)
        .current_dir(
            copy.parent()
                .ok_or_else(|| io::Error::other("卸载副本路径无效。"))?,
        )
        .arg("--uninstall")
        .creation_flags(0x0800_0000);
    if let Err(error) = command.spawn() {
        remove_worker_copy(&copy);
        return Err(io::Error::other(format!("无法重新打开安装向导：{error}")));
    }
    elevation::schedule_delete_on_reboot(&copy);
    Ok(())
}

#[cfg(not(glide_uninstaller))]
fn check_destination(options: &InstallOptions) -> Result<String, String> {
    engine::ensure_update_allowed(options).map_err(|error| error.to_string())?;
    let target = engine::resolve_install_target(options).map_err(|error| error.to_string())?;
    engine::validate_capacity(&target).map_err(|error| error.to_string())
}

#[cfg(not(glide_uninstaller))]
fn launch_installed_app(session: &Session) -> Result<(), String> {
    if UNINSTALL_ONLY || session.mode == "uninstall" {
        return Err("卸载模式不支持启动应用。".into());
    }
    let record = engine::find_install().ok_or_else(|| "未找到已安装的 Glide-Dock。".to_string())?;
    let executable = record.install_directory.join("glide-dock.exe");
    if !executable.is_file() {
        return Err("未找到已安装的 Glide-Dock 主程序。".into());
    }
    dock_platform_windows::process::spawn_unelevated(&executable, &record.install_directory)
        .map_err(|error| format!("无法启动 Glide-Dock：{error}"))
}

#[cfg(not(glide_uninstaller))]
fn start_install(session: &Session, options: InstallOptions) -> Result<String, String> {
    if UNINSTALL_ONLY || session.mode == "uninstall" {
        return Err("当前向导只允许卸载。".into());
    }
    if options.update != (session.mode == "update") {
        return Err("安装方式已变更，请重新打开安装程序。".into());
    }
    match &session.existing {
        Some(record)
            if options.update
                && options.scope == record.scope
                && same_path(&options.install_directory, &record.install_directory) => {}
        None if !options.update => {}
        _ => return Err("安装位置已变更，请重新打开安装程序。".into()),
    }
    check_destination(&options)?;
    start_operation(session, OperationRequest::Install(options))
}

fn start_uninstall(session: &Session) -> Result<String, String> {
    if session.mode != "uninstall" {
        return Err("没有找到可以卸载的 Glide-Dock。".into());
    }
    let record = session
        .existing
        .as_ref()
        .ok_or_else(|| "安装记录已变更。请重新打开向导。".to_string())?;
    engine::verify_uninstall_target(record).map_err(|error| error.to_string())?;
    let request = UninstallRequest {
        record: record.clone(),
    };
    start_operation(session, OperationRequest::Uninstall(request))
}

fn start_operation(session: &Session, request: OperationRequest) -> Result<String, String> {
    let source = std::env::current_exe().map_err(|error| error.to_string())?;
    let elevated = request.needs_elevation(dock_platform_windows::is_elevated());
    start_operation_with(
        session,
        request,
        elevated,
        &source,
        &|executable, args| {
            dock_platform_windows::process::spawn_elevated_detached(executable, &args.join(" "))
                .map_err(|error| {
                    let canceled = dock_platform_windows::process::elevation_canceled(&error);
                    (error.to_string(), canceled)
                })
        },
        &|request, token| {
            std::thread::Builder::new()
                .name("glide-operation".into())
                .spawn(move || {
                    run_operation(request, &token);
                })
                .map(|_| ())
                .map_err(|error| error.to_string())
        },
    )
}

fn start_operation_with(
    session: &Session,
    request: OperationRequest,
    elevated: bool,
    source: &Path,
    spawn_elevated: &impl Fn(&Path, &[&str]) -> Result<(), (String, bool)>,
    execute_local: &impl Fn(OperationRequest, String) -> Result<(), String>,
) -> Result<String, String> {
    #[cfg(glide_uninstaller)]
    let _ = &request;
    let mut active = session
        .operation
        .lock()
        .map_err(|_| "安装状态不可用。".to_string())?;
    if active.is_some() {
        return Err("另一个 Glide-Dock 安装操作正在进行。".into());
    }
    let executable = elevation::operation_executable(
        source,
        session
            .existing
            .as_ref()
            .map(|record| record.install_directory.as_path()),
    )
    .map_err(|error| error.to_string())?;
    let token = format!("{}-{}", std::process::id(), unique_nanos());
    sweep_stale_status_files(Some(&token));
    write_status(
        &token,
        OperationStatus {
            percent: 1,
            message: if elevated {
                "等待管理员确认…"
            } else {
                "正在准备…"
            }
            .into(),
            phase: "running".into(),
            warnings: Vec::new(),
        },
    )
    .map_err(|error| format!("无法准备安装状态：{error}"))?;
    let result = if elevated {
        // Share the wizard's status directory with the elevated worker: under
        // cross-account UAC the worker runs as a different user whose %TEMP%
        // differs, so without this the wizard would poll forever at 1%. Quote it
        // because the path may contain spaces and args are joined verbatim.
        let status_dir =
            dock_platform_windows::process::quote_argument(&status_dir().to_string_lossy());
        request
            .worker_payload()
            .map_err(|error| (error, false))
            .and_then(|(operation, payload)| {
                spawn_elevated(
                    &executable,
                    &[WORKER_FLAG, operation, &token, &payload, &status_dir],
                )
            })
    } else {
        execute_local(request, token.clone()).map_err(|error| (error, false))
    };
    if let Err((error, canceled)) = result {
        let _ = fs::remove_file(status_path(&token));
        return Err(if canceled {
            "你已取消管理员确认，没有更改系统设置。".into()
        } else {
            format!("无法开始操作：{error}")
        });
    }
    *active = Some(token.clone());
    Ok(token)
}

#[derive(Serialize, Deserialize)]
struct UninstallRequest {
    record: InstallRecord,
}

enum OperationRequest {
    #[cfg(not(glide_uninstaller))]
    Install(InstallOptions),
    Uninstall(UninstallRequest),
}

impl OperationRequest {
    fn needs_elevation(&self, already_elevated: bool) -> bool {
        self.scope() == InstallScope::AllUsers && !already_elevated
    }
    fn scope(&self) -> InstallScope {
        match self {
            #[cfg(not(glide_uninstaller))]
            Self::Install(options) => options.scope,
            Self::Uninstall(request) => request.record.scope,
        }
    }
    fn worker_payload(&self) -> Result<(&'static str, String), String> {
        match self {
            #[cfg(not(glide_uninstaller))]
            Self::Install(options) => encode(options).map(|payload| ("install", payload)),
            Self::Uninstall(request) => encode(request).map(|payload| ("uninstall", payload)),
        }
        .map_err(|error| error.to_string())
    }
}

/// A running operation whose status file has not been updated for this long is
/// treated as a dead/hung worker so the wizard stops polling forever.
const OPERATION_WATCHDOG_SECS: u64 = 120;

fn operation_status(token: String, session: &Session) -> Result<OperationStatus, String> {
    let active = session
        .operation
        .lock()
        .map_err(|_| "安装状态不可用。".to_string())?;
    if active.as_deref() != Some(&token) {
        return Err("安装操作已过期。".into());
    }
    let path = status_path(&token);
    let text = fs::read_to_string(&path).map_err(|error| format!("读取安装进度失败：{error}"))?;
    let status: OperationStatus =
        serde_json::from_str(&text).map_err(|error| format!("安装进度格式无效：{error}"))?;
    if status.phase == "running" {
        let stale = fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|elapsed| {
                elapsed > std::time::Duration::from_secs(OPERATION_WATCHDOG_SECS)
            });
        if stale {
            let failed = OperationStatus {
                percent: status.percent,
                message: "安装程序长时间无响应，可能已意外退出。请关闭向导后重试。".into(),
                phase: "failed".into(),
                warnings: status.warnings,
            };
            let _ = write_status(&token, failed.clone());
            return Ok(failed);
        }
    }
    Ok(status)
}

fn finish_operation(token: String, session: &Session) -> Result<(), String> {
    let mut active = session
        .operation
        .lock()
        .map_err(|_| "安装状态不可用。".to_string())?;
    if active.as_deref() != Some(&token) {
        return Err("安装操作已过期。".into());
    }
    let status = fs::read_to_string(status_path(&token)).map_err(|error| error.to_string())?;
    let status: OperationStatus =
        serde_json::from_str(&status).map_err(|error| error.to_string())?;
    if status.phase == "running" {
        return Err("安装操作仍在进行。".into());
    }
    fs::remove_file(status_path(&token)).map_err(|error| error.to_string())?;
    sweep_stale_status_files(None);
    *active = None;
    Ok(())
}

fn run_worker(args: &[String]) -> i32 {
    // args: [flag, operation, token, payload, status_dir?]. The optional fifth
    // argument carries the wizard's status directory so an elevated worker running
    // as a different user still writes progress where the wizard polls for it.
    if args.len() != 4 && args.len() != 5 {
        return 2;
    }
    if let Some(dir) = args.get(4) {
        let path = PathBuf::from(dir);
        if path.is_absolute() {
            let _ = STATUS_DIR_OVERRIDE.set(path);
        }
    }
    let token = &args[2];
    if !valid_token(token) {
        return 2;
    }
    let request = match args[1].as_str() {
        #[cfg(not(glide_uninstaller))]
        "install" => decode::<InstallOptions>(&args[3]).map(OperationRequest::Install),
        "uninstall" => decode::<UninstallRequest>(&args[3]).map(OperationRequest::Uninstall),
        _ => Err("未知的安装工作类型。".into()),
    };
    match request {
        Ok(request) => run_operation(request, token),
        Err(error) => fail_operation(token, 1, error),
    }
}

fn run_operation(request: OperationRequest, token: &str) -> i32 {
    let uninstalling = matches!(request, OperationRequest::Uninstall(_));
    let mut current_percent = 1;
    let outcome = match request {
        #[cfg(not(glide_uninstaller))]
        OperationRequest::Install(options) => (|| {
            engine::install(&options, |progress| {
                let percent = 4 + (u16::from(progress.percent) * 90 / 100) as u8;
                report_operation_progress(token, &mut current_percent, percent, progress.message);
            })
            .map_err(|error| error.to_string())?;
            // The Dock owns first-run defaults. Setup never writes an elevated user's profile.
            let mut warnings = Vec::new();
            if options.launch_after_install {
                report_operation_progress(token, &mut current_percent, 96, "正在启动 Glide-Dock…");
                let executable = options.install_directory.join("glide-dock.exe");
                if let Err(error) = dock_platform_windows::process::spawn_unelevated(
                    &executable,
                    &options.install_directory,
                ) {
                    warnings.push(format!("程序已更新，但 Dock 未能启动：{error}"));
                }
            }
            Ok(warnings)
        })(),
        OperationRequest::Uninstall(request) => (|| {
            let config = dock_storage::config_dir();
            report_operation_progress(token, &mut current_percent, 5, "正在检查登录启动项…");
            startup::remove_for_install_with_elevation(
                &request.record.install_directory,
                &config,
                &elevation::elevate_startup_task,
            )
            .map_err(|error| format!("无法移除 Glide-Dock 的登录启动项：{error}"))?;
            let warnings = engine::uninstall(&request.record, |progress| {
                report_operation_progress(
                    token,
                    &mut current_percent,
                    progress.percent,
                    progress.message,
                );
            })
            .map_err(|error| error.to_string())?;
            Ok(warnings)
        })(),
    };
    match outcome {
        Ok(warnings) => {
            let message = if uninstalling {
                "Glide-Dock 已卸载。"
            } else {
                "Glide-Dock 已安装。"
            }
            .to_string();
            let _ = write_status(
                token,
                OperationStatus {
                    percent: 100,
                    message,
                    phase: "complete".into(),
                    warnings,
                },
            );
            0
        }
        Err(error) => fail_operation(token, current_percent.min(99), error),
    }
}

fn fail_operation(token: &str, percent: u8, message: String) -> i32 {
    let _ = write_status(
        token,
        OperationStatus {
            percent,
            message,
            phase: "failed".into(),
            warnings: Vec::new(),
        },
    );
    1
}

fn report_operation_progress(
    token: &str,
    current: &mut u8,
    percent: u8,
    message: impl Into<String>,
) {
    *current = (*current).max(percent).min(99);
    let _ = write_status(
        token,
        OperationStatus {
            percent: *current,
            message: message.into(),
            phase: "running".into(),
            warnings: Vec::new(),
        },
    );
}

fn encode<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    Ok(serde_json::to_vec(value)?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn decode<T: serde::de::DeserializeOwned>(hex: &str) -> Result<T, String> {
    if !hex.len().is_multiple_of(2) || hex.len() > 4 * 1024 * 1024 {
        return Err("工作进程参数长度无效。".into());
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for pair in pairs {
        let pair = std::str::from_utf8(pair).map_err(|error| error.to_string())?;
        bytes.push(u8::from_str_radix(pair, 16).map_err(|error| error.to_string())?);
    }
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn unique_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos())
}

fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 64
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
pub(crate) fn test_data_dir() -> PathBuf {
    // Keep test files inside the workspace so restrictive build sandboxes
    // (which deny writes to %TEMP%) can still run the suite.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root exists")
        .join("target")
        .join("test-data");
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Status directory override set by an elevated worker so it writes progress
/// into the originating wizard's (possibly different-user) temp directory.
static STATUS_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

fn status_dir() -> PathBuf {
    if let Some(dir) = STATUS_DIR_OVERRIDE.get() {
        return dir.clone();
    }
    #[cfg(test)]
    {
        test_data_dir()
    }
    #[cfg(not(test))]
    {
        std::env::temp_dir()
    }
}

fn status_path(token: &str) -> PathBuf {
    status_dir().join(format!("Glide-Dock-Setup-{token}.json"))
}

const STALE_STATUS_MAX_AGE: Duration = Duration::from_secs(24 * 3600);

fn sweep_stale_status_files(keep_token: Option<&str>) {
    let Ok(entries) = fs::read_dir(status_dir()) else {
        return;
    };
    let keep_json = keep_token.map(|t| format!("Glide-Dock-Setup-{t}.json"));
    let keep_tmp = keep_token.map(|t| format!("Glide-Dock-Setup-{t}.tmp"));
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("Glide-Dock-Setup-")
            || !(name_str.ends_with(".json") || name_str.ends_with(".tmp"))
        {
            continue;
        }
        if keep_json.as_deref() == Some(name_str) || keep_tmp.as_deref() == Some(name_str) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|elapsed| elapsed > STALE_STATUS_MAX_AGE);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn write_status(token: &str, status: OperationStatus) -> io::Result<()> {
    if !valid_token(token) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid operation id",
        ));
    }
    let target = status_path(token);
    let temporary = target.with_extension("tmp");
    fs::write(
        &temporary,
        serde_json::to_vec(&status).map_err(io::Error::other)?,
    )?;
    match fs::rename(&temporary, &target) {
        Ok(()) => Ok(()),
        Err(error) if target.exists() => {
            fs::remove_file(&target)?;
            fs::rename(temporary, target).map_err(|_| error)
        }
        Err(error) => {
            let _ = fs::remove_file(temporary);
            Err(error)
        }
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    fn request(scope: InstallScope) -> OperationRequest {
        let directory = test_data_dir().join("Glide-Dock-operation-test-target");
        #[cfg(glide_uninstaller)]
        {
            OperationRequest::Uninstall(UninstallRequest {
                record: InstallRecord {
                    scope,
                    version: Some("0.4.2".into()),
                    install_directory: directory,
                },
            })
        }
        #[cfg(not(glide_uninstaller))]
        {
            OperationRequest::Install(InstallOptions {
                scope,
                install_directory: directory,
                create_desktop_shortcut: false,
                launch_after_install: false,
                update: false,
            })
        }
    }

    #[test]
    fn canceled_operation_uac_leaves_original_file_and_allows_retry() {
        let session = Session {
            mode: "install",
            auto_update: false,
            existing: None,
            operation: Mutex::new(None),
        };
        let source = std::env::current_exe().unwrap();
        let before = fs::metadata(&source).unwrap().len();
        let captured = std::cell::RefCell::new(String::new());
        let error = start_operation_with(
            &session,
            request(InstallScope::AllUsers),
            true,
            &source,
            &|executable, args| {
                assert_eq!(executable, source);
                *captured.borrow_mut() = args[2].to_string();
                Err(("canceled".into(), true))
            },
            &|_, _| panic!("UAC cancellation must not execute locally"),
        )
        .unwrap_err();
        assert!(error.contains("取消管理员确认"));
        assert!(session.operation.lock().unwrap().is_none());
        assert!(!status_path(&captured.borrow()).exists());
        assert_eq!(fs::metadata(&source).unwrap().len(), before);
        let token = start_operation_with(
            &session,
            request(InstallScope::AllUsers),
            true,
            &source,
            &|executable, _| {
                assert_eq!(executable, source);
                Ok(())
            },
            &|_, _| panic!("An elevated worker was requested"),
        )
        .unwrap();
        assert_eq!(
            session.operation.lock().unwrap().as_deref(),
            Some(token.as_str())
        );
        fs::remove_file(status_path(&token)).unwrap();
    }

    #[test]
    fn local_and_already_elevated_operations_do_not_launch_a_process() {
        for (scope, already_elevated) in [
            (InstallScope::CurrentUser, false),
            (InstallScope::AllUsers, true),
        ] {
            let session = Session {
                mode: "install",
                auto_update: false,
                existing: None,
                operation: Mutex::new(None),
            };
            let request = request(scope);
            let elevated = request.needs_elevation(already_elevated);
            assert!(!elevated);
            let captured = std::cell::RefCell::new(None);
            let token = start_operation_with(
                &session,
                request,
                elevated,
                &std::env::current_exe().unwrap(),
                &|_, _| panic!("An operation with sufficient privileges must stay in-process"),
                &|request, token| {
                    assert_eq!(request.scope(), scope);
                    *captured.borrow_mut() = Some(token);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(captured.borrow().as_deref(), Some(token.as_str()));
            assert_eq!(
                session.operation.lock().unwrap().as_deref(),
                Some(token.as_str())
            );
            fs::remove_file(status_path(&token)).unwrap();
        }
    }

    #[test]
    fn failed_background_dispatch_leaves_no_active_operation() {
        let session = Session {
            mode: "install",
            auto_update: false,
            existing: None,
            operation: Mutex::new(None),
        };
        let captured = std::cell::RefCell::new(String::new());
        let error = start_operation_with(
            &session,
            request(InstallScope::CurrentUser),
            false,
            &std::env::current_exe().unwrap(),
            &|_, _| panic!("A local operation must not launch a worker"),
            &|_, token| {
                *captured.borrow_mut() = token;
                Err("thread unavailable".into())
            },
        )
        .unwrap_err();
        assert!(error.contains("thread unavailable"));
        assert!(session.operation.lock().unwrap().is_none());
        assert!(!status_path(&captured.borrow()).exists());
    }

    #[test]
    fn downloaded_installer_opens_install_or_update_directly() {
        assert_eq!(initial_mode(false, &[], false).unwrap(), "install");
        assert_eq!(initial_mode(false, &[], true).unwrap(), "update");
        assert_eq!(
            initial_mode(false, &["--update".into()], true).unwrap(),
            "update"
        );
        assert_eq!(
            initial_mode(false, &["--auto-update".into()], true).unwrap(),
            "update"
        );
    }

    #[test]
    fn auto_update_requires_a_registered_install_and_cannot_uninstall() {
        let auto_update = ["--auto-update".into()];
        assert!(initial_mode(false, &auto_update, false).is_err());
        assert!(initial_mode(true, &auto_update, true).is_err());
        assert!(
            initial_mode(false, &["--auto-update".into(), "--uninstall".into()], true).is_err()
        );
        assert_eq!(initial_mode(false, &auto_update, true).unwrap(), "update");
    }

    #[test]
    fn uninstaller_never_selects_install_or_update() {
        assert_eq!(initial_mode(true, &[], true).unwrap(), "uninstall");
        assert!(initial_mode(true, &[], false).is_err());
        assert!(initial_mode(true, &["--update".into()], true).is_err());
        assert!(initial_mode(true, &["--auto-update".into()], true).is_err());
        assert_eq!(
            initial_mode(false, &["--uninstall".into()], true).unwrap(),
            "uninstall"
        );
    }

    #[cfg(glide_uninstaller)]
    #[test]
    fn uninstaller_rejects_install_worker_even_with_direct_arguments() {
        let token = format!("{}-{}", std::process::id(), unique_nanos());
        let directory = test_data_dir().join(format!("Glide-Dock-rejected-install-{token}"));
        assert!(!directory.exists());
        for update in [false, true] {
            let options = serde_json::json!({
                "scope": "current-user",
                "install_directory": directory,
                "update": update,
            });
            let args = [
                WORKER_FLAG.into(),
                "install".into(),
                token.clone(),
                encode(&options).unwrap(),
            ];
            assert_eq!(run_worker(&args), 1);
            let status: OperationStatus =
                serde_json::from_slice(&fs::read(status_path(&token)).unwrap()).unwrap();
            assert_eq!(status.phase, "failed");
            assert_eq!(status.message, "未知的安装工作类型。");
            fs::remove_file(status_path(&token)).unwrap();
            assert!(!directory.exists());
        }
    }
}
