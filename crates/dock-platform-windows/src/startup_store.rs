//! Microsoft Store autostart via the package `desktop:StartupTask` extension.

use std::io;

use windows::ApplicationModel::{StartupTask, StartupTaskState};
use windows::core::HSTRING;

use crate::startup::{StartupMode, StartupState};
use crate::winrt::{await_operation, block_on_mta};

/// Must match `desktop:StartupTask/@TaskId` in the MSIX manifest.
const TASK_ID: &str = "GlideDockStartup";

fn with_task<T: Send + 'static>(
    work: impl FnOnce(&StartupTask) -> windows::core::Result<T> + Send + 'static,
) -> io::Result<T> {
    block_on_mta(move || {
        let task = await_operation(&StartupTask::GetAsync(&HSTRING::from(TASK_ID))?)?;
        work(&task)
    })
}

pub(super) fn query() -> io::Result<StartupState> {
    let state = with_task(|task| task.State())?;
    Ok(StartupState {
        enabled: matches!(
            state,
            StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy
        ),
        preferred: StartupMode::Task,
        executable: std::env::current_exe().ok(),
    })
}

pub(super) fn enable() -> io::Result<Option<String>> {
    let state = with_task(|task| {
        task.RequestEnableAsync()
            .and_then(|operation| await_operation(&operation))
    })?;
    match state {
        StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy => Ok(None),
        StartupTaskState::DisabledByUser => Ok(Some(
            "自启动已在任务管理器中被禁用，请在「任务管理器 → 启动应用」中重新启用 Glide-Dock。"
                .into(),
        )),
        _ => Ok(Some("系统未允许启用自启动，请稍后重试。".into())),
    }
}

pub(super) fn disable() -> io::Result<()> {
    with_task(|task| task.Disable())
}
