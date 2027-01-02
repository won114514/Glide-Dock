//! Run blocking validation, UAC and status I/O away from GPUI's UI thread.
use super::*;
use crate::{OPERATION_WATCHDOG_SECS, finish_operation, operation_status, start_uninstall};
use std::time::{Duration, Instant};

pub(super) enum Job {
    #[cfg(not(glide_uninstaller))]
    Install(crate::InstallOptions),
    Uninstall {
        delete_data: bool,
    },
}

pub(super) enum Event {
    Running(u8, String),
    Done(Vec<String>),
    Failed(String),
    Interrupted(String),
}

pub(super) fn watch(session: &Session, job: Job, events: &async_channel::Sender<Event>) -> Event {
    let delete_data = matches!(job, Job::Uninstall { delete_data: true });
    let result = match job {
        #[cfg(not(glide_uninstaller))]
        Job::Install(options) => crate::start_install(session, options),
        Job::Uninstall { .. } => start_uninstall(session),
    };
    let token = match result {
        Ok(token) => token,
        Err(message) => return Event::Failed(message),
    };
    let mut last_read = Instant::now();
    let mut last_progress = None;
    loop {
        match operation_status(token.clone(), session) {
            Ok(status) if status.phase == "running" => {
                last_read = Instant::now();
                let next = (status.percent, status.message);
                if last_progress.as_ref() != Some(&next) {
                    if events
                        .send_blocking(Event::Running(next.0, next.1.clone()))
                        .is_err()
                    {
                        return Event::Interrupted("安装窗口已关闭。".into());
                    }
                    last_progress = Some(next);
                }
            }
            Ok(status) => {
                if let Err(e) = finish_operation(token, session) {
                    return Event::Interrupted(format!(
                        "{}\n无法清理操作状态：{e}",
                        status.message
                    ));
                }
                if status.phase != "complete" {
                    return Event::Failed(status.message);
                }
                let mut warnings = status.warnings;
                // The elevated worker may be running under another administrator account.
                // Only the initiating user may remove their profile, and only after success.
                if delete_data {
                    let _ = events.send_blocking(Event::Running(99, "正在清理个人数据…".into()));
                    if let Err(error) = engine::remove_user_data() {
                        warnings.push(format!("程序已卸载，但个人数据清理未完成：{error}"));
                    }
                }
                return Event::Done(warnings);
            }
            Err(e) if last_read.elapsed() >= Duration::from_secs(OPERATION_WATCHDOG_SECS) => {
                return Event::Interrupted(format!("{e}。请等待后台任务结束后重新打开程序。"));
            }
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}
