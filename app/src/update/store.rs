//! Microsoft Store update checks via Windows.Services.Store.
//!
//! The Store stays the only delivery channel: the app queries available
//! package updates and hands download/install back to the Store.

use std::sync::{Arc, Mutex};

use dock_core::LockRecover;
use dock_platform_windows::winrt::{await_operation, await_operation_with_progress, block_on_mta};
use windows::Services::Store::{StoreContext, StorePackageUpdateState};

use super::storage::{format_last_checked, save_snapshot, state_path, unix_now};
use super::{UpdateSnapshot, notify_owner};

fn persist_and_notify(state: &UpdateSnapshot, owner: isize) {
    if let Some(path) = state_path() {
        save_snapshot(&path, state);
    }
    notify_owner(owner);
}

pub(super) fn run_check(snapshot: &Arc<Mutex<UpdateSnapshot>>, owner: isize) {
    {
        let mut state = snapshot.lock_recover();
        if state.checking || state.launching {
            return;
        }
        state.checking = true;
        state.error.clear();
        state.status = "正在向 Microsoft Store 检查更新…".into();
    }
    notify_owner(owner);

    let result = block_on_mta(|| {
        let context = StoreContext::GetDefault()?;
        let updates = await_operation(&context.GetAppAndOptionalStorePackageUpdatesAsync()?)?;
        if updates.Size()? == 0 {
            return Ok(None);
        }
        let version = updates.GetAt(0)?.Package()?.Id()?.Version()?;
        Ok(Some(format!(
            "{}.{}.{}.{}",
            version.Major, version.Minor, version.Build, version.Revision
        )))
    });

    let mut state = snapshot.lock_recover();
    state.checking = false;
    state.last_checked = unix_now();
    state.last_check_text = format_last_checked(state.last_checked, unix_now());
    match result {
        Ok(None) => {
            state.latest_version.clear();
            state.status = "当前已是最新版本（Microsoft Store）。".into();
        }
        Ok(Some(version)) => {
            state.latest_version = version.clone();
            state.status = format!("发现新版本 v{version}，可交由 Microsoft Store 下载安装。");
        }
        Err(error) => {
            state.error = format!("商店更新检查失败：{error}");
            state.status = state.error.clone();
        }
    }
    persist_and_notify(&state, owner);
}

pub(super) fn request_install(snapshot: &Arc<Mutex<UpdateSnapshot>>, owner: isize) {
    {
        let mut state = snapshot.lock_recover();
        if state.checking || state.launching {
            return;
        }
        state.launching = true;
        state.error.clear();
        state.status = "正在交由 Microsoft Store 下载安装…".into();
    }
    notify_owner(owner);

    let result = block_on_mta(|| {
        let context = StoreContext::GetDefault()?;
        let updates = await_operation(&context.GetAppAndOptionalStorePackageUpdatesAsync()?)?;
        if updates.Size()? == 0 {
            return Ok(None);
        }
        let outcome = await_operation_with_progress(
            &context.RequestDownloadAndInstallStorePackageUpdatesAsync(&updates)?,
        )?;
        Ok(Some(outcome.OverallState()?))
    });

    let mut state = snapshot.lock_recover();
    state.launching = false;
    match result {
        Ok(None) => {
            state.latest_version.clear();
            state.status = "当前已是最新版本（Microsoft Store）。".into();
        }
        Ok(Some(StorePackageUpdateState::Completed)) => {
            state.latest_version.clear();
            state.status = "Microsoft Store 更新已完成。".into();
        }
        Ok(Some(StorePackageUpdateState::Canceled)) => {
            state.status = "已取消商店更新。".into();
        }
        Ok(Some(
            StorePackageUpdateState::Pending
            | StorePackageUpdateState::Downloading
            | StorePackageUpdateState::Deploying,
        )) => {
            state.status = "Microsoft Store 正在后台下载安装，完成后自动生效。".into();
        }
        Ok(Some(_)) => {
            state.status =
                "商店更新未完成（可能受网络或电量限制），可在 Microsoft Store 中重试。".into();
        }
        Err(error) => {
            state.error = format!("商店更新失败：{error}");
            state.status = state.error.clone();
        }
    }
    persist_and_notify(&state, owner);
}
