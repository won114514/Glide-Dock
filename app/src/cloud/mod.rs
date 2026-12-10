//! Background cloud service managing device HWID, PKCE desktop auth,
//! and in-app feedback + recent log / attachment uploads.

mod auth;
mod config;
mod feedback;

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use dock_core::LockRecover;
use dock_core::settings_ipc::{SettingsAccountView, SettingsFeedbackView};
use dock_platform_windows::{DeviceProfile, collect_device_profile, short_hwid};
use serde_json::Value;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app::WM_APP_CLOUD_EVENT;
use crate::logging::recent_logs_summary;

use auth::{
    PendingPkceAuth, StoredAuthSession, begin_browser_auth, clear_session,
    exchange_code_for_session, load_session, revoke_session_on_server, save_session,
    verify_session_with_server,
};
use config::resolve_api_origin;
use feedback::{FeedbackSubmitInput, submit_feedback};

enum CloudCommand {
    StartAuth,
    CancelAuth,
    LoopbackCallback(Result<(String, String), String>),
    SubmitManualCode(String),
    Logout,
    ClearAccountError,
    ClearFeedbackNotice,
    SubmitFeedback(FeedbackSubmitInput),
}

#[derive(Clone)]
struct CloudState {
    account: SettingsAccountView,
    feedback: SettingsFeedbackView,
}

/// Thread-safe handle to the background cloud worker.
#[derive(Clone)]
pub(crate) struct CloudService {
    enabled: bool,
    api_origin: String,
    profile: Arc<DeviceProfile>,
    state: Arc<Mutex<CloudState>>,
    commands: Sender<CloudCommand>,
}

impl CloudService {
    pub(crate) fn new(enabled: bool, install_mode: &str, owner: isize) -> Self {
        let api_origin = resolve_api_origin();
        let profile = Arc::new(collect_device_profile(install_mode));
        let hwid_short = short_hwid(&profile.hwid);
        let device_model = if profile.device_model.is_empty() {
            profile.device_name.clone()
        } else {
            profile.device_model.clone()
        };
        let (_, _, logs_summary) = recent_logs_summary(&dock_storage::log_dir());

        let persisted = if enabled {
            load_session(&dock_storage::auth_session_path(), &profile.hwid)
        } else {
            None
        };

        let account = SettingsAccountView {
            logged_in: persisted.is_some(),
            authorizing: false,
            user_name: persisted
                .as_ref()
                .map(|s| s.user.display_name.clone())
                .unwrap_or_default(),
            user_email: persisted
                .as_ref()
                .map(|s| s.user.email.clone())
                .unwrap_or_default(),
            user_role: persisted
                .as_ref()
                .map(|s| s.user.role.clone())
                .unwrap_or_default(),
            hwid_short,
            device_model,
            os_version: profile.os_version.clone(),
            gpu_name: profile.gpu_name.clone(),
            status: if let Some(ref s) = persisted {
                format!("已授权登录：{}", s.user.display_name)
            } else {
                "尚未绑定官网账号".into()
            },
            error: String::new(),
            api_origin: api_origin.clone(),
        };

        let feedback = SettingsFeedbackView {
            submitting: false,
            stage: String::new(),
            recent_logs_summary: logs_summary,
            last_ticket_code: String::new(),
            last_ticket_url: String::new(),
            error: String::new(),
        };

        let state = Arc::new(Mutex::new(CloudState { account, feedback }));
        let (commands, receiver) = mpsc::channel();

        if enabled {
            let worker_state = Arc::clone(&state);
            let worker_profile = Arc::clone(&profile);
            let worker_origin = api_origin.clone();
            let worker_sender = commands.clone();
            if let Err(error) = thread::Builder::new()
                .name("glide-cloud-worker".into())
                .spawn(move || {
                    cloud_worker(
                        receiver,
                        worker_sender,
                        worker_state,
                        worker_profile,
                        worker_origin,
                        persisted,
                        owner,
                    );
                })
            {
                tracing::error!(%error, "could not start cloud worker");
            }
        }

        Self {
            enabled,
            api_origin,
            profile,
            state,
            commands,
        }
    }

    pub(crate) fn profile(&self) -> &DeviceProfile {
        &self.profile
    }

    pub(crate) fn api_origin(&self) -> &str {
        &self.api_origin
    }

    pub(crate) fn account_view(&self) -> SettingsAccountView {
        self.state.lock_recover().account.clone()
    }

    pub(crate) fn feedback_view(&self) -> SettingsFeedbackView {
        let mut view = self.state.lock_recover().feedback.clone();
        let (_, _, summary) = recent_logs_summary(&dock_storage::log_dir());
        view.recent_logs_summary = summary;
        view
    }

    pub(crate) fn start_auth(&self) {
        if !self.enabled {
            return;
        }
        let _ = self.commands.send(CloudCommand::StartAuth);
    }

    pub(crate) fn cancel_auth(&self) {
        if !self.enabled {
            return;
        }
        let _ = self.commands.send(CloudCommand::CancelAuth);
    }

    pub(crate) fn submit_manual_code(&self, code: String) {
        if !self.enabled {
            return;
        }
        let _ = self.commands.send(CloudCommand::SubmitManualCode(code));
    }

    pub(crate) fn logout(&self) {
        if !self.enabled {
            return;
        }
        let _ = self.commands.send(CloudCommand::Logout);
    }

    pub(crate) fn clear_account_error(&self) {
        if !self.enabled {
            return;
        }
        let _ = self.commands.send(CloudCommand::ClearAccountError);
    }

    pub(crate) fn clear_feedback_notice(&self) {
        if !self.enabled {
            return;
        }
        let _ = self.commands.send(CloudCommand::ClearFeedbackNotice);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn submit_feedback(
        &self,
        category: String,
        title: String,
        description: String,
        attach_logs: bool,
        extra_files: Vec<String>,
        diagnostic_report: String,
        runtime_info: Value,
    ) {
        if !self.enabled {
            return;
        }
        let _ = self
            .commands
            .send(CloudCommand::SubmitFeedback(FeedbackSubmitInput {
                category,
                title,
                description,
                attach_logs,
                extra_files,
                diagnostic_report,
                runtime_info,
            }));
    }
}

fn cloud_worker(
    receiver: Receiver<CloudCommand>,
    self_sender: Sender<CloudCommand>,
    state: Arc<Mutex<CloudState>>,
    profile: Arc<DeviceProfile>,
    api_origin: String,
    initial_session: Option<StoredAuthSession>,
    owner: isize,
) {
    let session_path = dock_storage::auth_session_path();
    let mut active_session = initial_session;
    let mut pending_auth: Option<PendingPkceAuth> = None;

    if let Some(ref sess) = active_session {
        match verify_session_with_server(&api_origin, sess) {
            Ok(Some(fresh_user)) => {
                if let Some(s) = active_session.as_mut() {
                    s.user = fresh_user.clone();
                    let _ = save_session(&session_path, s);
                }
                let mut guard = state.lock_recover();
                guard.account.logged_in = true;
                guard.account.user_name = fresh_user.display_name.clone();
                guard.account.user_email = fresh_user.email;
                guard.account.user_role = fresh_user.role;
                guard.account.error.clear();
                guard.account.status = format!("已授权登录：{}", fresh_user.display_name);
                drop(guard);
                notify_owner(owner);
            }
            Ok(None) => {
                clear_session(&session_path);
                active_session = None;
                let mut guard = state.lock_recover();
                guard.account.logged_in = false;
                guard.account.user_name.clear();
                guard.account.user_email.clear();
                guard.account.user_role.clear();
                guard.account.status = "桌面端授权已过期或被吊销，请重新登录".into();
                drop(guard);
                notify_owner(owner);
            }
            Err(error) => {
                tracing::debug!(%error, "startup session verify skipped while offline");
            }
        }
    }

    while let Ok(cmd) = receiver.recv() {
        match cmd {
            CloudCommand::StartAuth => {
                if let Some(prev) = pending_auth.take() {
                    prev.cancel.store(true, Ordering::Relaxed);
                }
                {
                    let mut guard = state.lock_recover();
                    guard.account.authorizing = true;
                    guard.account.error.clear();
                    guard.account.status = "正在浏览器中等待授权确认...".into();
                }
                notify_owner(owner);

                let cb_sender = self_sender.clone();
                match begin_browser_auth(&api_origin, &profile, move |res| {
                    let _ = cb_sender.send(CloudCommand::LoopbackCallback(res));
                }) {
                    Ok(pending) => {
                        pending_auth = Some(pending);
                    }
                    Err(error) => {
                        let mut guard = state.lock_recover();
                        guard.account.authorizing = false;
                        guard.account.error = error;
                        guard.account.status = "未能发起浏览器授权".into();
                        drop(guard);
                        notify_owner(owner);
                    }
                }
            }
            CloudCommand::CancelAuth => {
                if let Some(prev) = pending_auth.take() {
                    prev.cancel.store(true, Ordering::Relaxed);
                }
                let mut guard = state.lock_recover();
                guard.account.authorizing = false;
                guard.account.error.clear();
                guard.account.status = if guard.account.logged_in {
                    format!("已授权登录：{}", guard.account.user_name)
                } else {
                    "已取消授权请求".into()
                };
                drop(guard);
                notify_owner(owner);
            }
            CloudCommand::LoopbackCallback(outcome) => {
                match outcome {
                    Ok((code, _state)) => {
                        let Some(pending) = pending_auth.take() else {
                            continue;
                        };
                        finish_code_exchange(
                            &api_origin,
                            &session_path,
                            &code,
                            &pending.code_verifier,
                            &pending.hwid,
                            &mut active_session,
                            &state,
                            owner,
                        );
                    }
                    Err(error) => {
                        // Keep `pending_auth` alive unless user explicitly cancels so manual code paste stays valid.
                        let still_pending = pending_auth.is_some();
                        if !still_pending {
                            continue;
                        }
                        let mut guard = state.lock_recover();
                        guard.account.authorizing = false;
                        if !guard.account.logged_in && !error.contains("已取消") {
                            guard.account.error = error;
                            guard.account.status = "浏览器回调未完成，请重试或粘贴授权码".into();
                        }
                        drop(guard);
                        notify_owner(owner);
                    }
                }
            }
            CloudCommand::SubmitManualCode(code) => {
                let trimmed = code.trim().to_string();
                if trimmed.is_empty() {
                    let mut guard = state.lock_recover();
                    guard.account.error = "请先粘贴来自官网授权页的一次性授权码。".into();
                    drop(guard);
                    notify_owner(owner);
                    continue;
                }
                let Some(pending) = pending_auth.take() else {
                    let mut guard = state.lock_recover();
                    guard.account.error = "请先点击“浏览器授权登录”发起授权请求。".into();
                    drop(guard);
                    notify_owner(owner);
                    continue;
                };
                pending.cancel.store(true, Ordering::Relaxed);
                finish_code_exchange(
                    &api_origin,
                    &session_path,
                    &trimmed,
                    &pending.code_verifier,
                    &pending.hwid,
                    &mut active_session,
                    &state,
                    owner,
                );
            }
            CloudCommand::Logout => {
                if let Some(prev) = pending_auth.take() {
                    prev.cancel.store(true, Ordering::Relaxed);
                }
                if let Some(sess) = active_session.take() {
                    revoke_session_on_server(&api_origin, &sess);
                }
                clear_session(&session_path);
                {
                    let mut guard = state.lock_recover();
                    guard.account.logged_in = false;
                    guard.account.authorizing = false;
                    guard.account.user_name.clear();
                    guard.account.user_email.clear();
                    guard.account.user_role.clear();
                    guard.account.error.clear();
                    guard.account.status = "已退出官网账号授权".into();
                    guard.feedback.submitting = false;
                    guard.feedback.error.clear();
                    guard.feedback.stage.clear();
                    guard.feedback.last_ticket_code.clear();
                    guard.feedback.last_ticket_url.clear();
                }
                notify_owner(owner);
            }
            CloudCommand::ClearAccountError => {
                state.lock_recover().account.error.clear();
                notify_owner(owner);
            }
            CloudCommand::ClearFeedbackNotice => {
                let mut guard = state.lock_recover();
                guard.feedback.error.clear();
                guard.feedback.stage.clear();
                guard.feedback.last_ticket_code.clear();
                guard.feedback.last_ticket_url.clear();
                drop(guard);
                notify_owner(owner);
            }
            CloudCommand::SubmitFeedback(input) => {
                let Some(ref sess) = active_session else {
                    let mut guard = state.lock_recover();
                    guard.feedback.submitting = false;
                    guard.feedback.error = "请先完成官网账号授权登录后再提交反馈。".into();
                    drop(guard);
                    notify_owner(owner);
                    continue;
                };

                {
                    let mut guard = state.lock_recover();
                    guard.feedback.submitting = true;
                    guard.feedback.error.clear();
                    guard.feedback.last_ticket_code.clear();
                    guard.feedback.last_ticket_url.clear();
                    guard.feedback.stage = "准备提交反馈...".into();
                }
                notify_owner(owner);

                let res = submit_feedback(&api_origin, sess, &profile, input, |stage_text| {
                    state.lock_recover().feedback.stage = stage_text.to_string();
                    notify_owner(owner);
                });

                match res {
                    Ok(done) => {
                        let mut guard = state.lock_recover();
                        guard.feedback.submitting = false;
                        guard.feedback.stage.clear();
                        guard.feedback.last_ticket_code = done.ticket_code;
                        guard.feedback.last_ticket_url = done.ticket_url;
                        guard.feedback.error.clear();
                    }
                    Err(error) => {
                        let mut guard = state.lock_recover();
                        guard.feedback.submitting = false;
                        guard.feedback.stage.clear();
                        guard.feedback.error = error;
                    }
                }
                notify_owner(owner);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_code_exchange(
    api_origin: &str,
    session_path: &std::path::Path,
    code: &str,
    code_verifier: &str,
    hwid: &str,
    active_session: &mut Option<StoredAuthSession>,
    state: &Arc<Mutex<CloudState>>,
    owner: isize,
) {
    match exchange_code_for_session(api_origin, code, code_verifier, hwid) {
        Ok(session) => {
            if let Err(err) = save_session(session_path, &session) {
                tracing::warn!(%err, "failed to save DPAPI auth session");
            }
            let display_name = session.user.display_name.clone();
            let email = session.user.email.clone();
            let role = session.user.role.clone();
            *active_session = Some(session);

            let mut guard = state.lock_recover();
            guard.account.logged_in = true;
            guard.account.authorizing = false;
            guard.account.user_name = display_name.clone();
            guard.account.user_email = email;
            guard.account.user_role = role;
            guard.account.error.clear();
            guard.account.status = format!("已授权登录：{display_name}");
            // Clear any stale feedback errors from pre-login state!
            guard.feedback.error.clear();
            guard.feedback.stage.clear();
        }
        Err(error) => {
            let mut guard = state.lock_recover();
            guard.account.authorizing = false;
            guard.account.error = error;
            guard.account.status = "授权码换取令牌失败".into();
        }
    }
    notify_owner(owner);
}

fn notify_owner(owner: isize) {
    if owner == 0 {
        return;
    }
    let hwnd = HWND(owner as *mut _);
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_CLOUD_EVENT, WPARAM(0), LPARAM(0));
    }
}
