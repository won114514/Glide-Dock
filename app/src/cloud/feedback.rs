//! In-app feedback creation & server-proxied attachment uploads.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use dock_platform_windows::DeviceProfile;
use dock_platform_windows::http::{ApiHttpRequest, api_request_json, api_upload_multipart};
use dock_storage::MAX_UPLOAD_LOG_SESSIONS;
use serde::Deserialize;
use serde_json::Value;

use crate::logging::build_recent_logs_zip;

use super::auth::StoredAuthSession;

const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;
const MAX_TOTAL_ATTACHMENTS: usize = 5;

#[derive(Deserialize)]
struct ApiEnvelope<T> {
    ok: bool,
    data: Option<T>,
    error: Option<ApiErrorBody>,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadAttachmentData {
    attachment_id: String,
}

#[derive(Deserialize)]
struct CreateFeedbackData {
    item: CreatedTicketItem,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatedTicketItem {
    id: String,
    ticket_code: String,
}

pub(super) struct FeedbackSubmitInput {
    pub(super) category: String,
    pub(super) title: String,
    pub(super) description: String,
    pub(super) attach_logs: bool,
    pub(super) extra_files: Vec<String>,
    pub(super) diagnostic_report: String,
    pub(super) runtime_info: Value,
}

pub(super) struct FeedbackSubmitResult {
    pub(super) ticket_code: String,
    pub(super) ticket_url: String,
}

pub(super) fn submit_feedback(
    api_origin: &str,
    session: &StoredAuthSession,
    profile: &DeviceProfile,
    input: FeedbackSubmitInput,
    mut on_stage: impl FnMut(&str),
) -> Result<FeedbackSubmitResult, String> {
    let mut pending_uploads: Vec<(String, &'static str, Vec<u8>)> = Vec::new();

    if input.attach_logs {
        on_stage("正在打包最近 3 次运行日志与诊断快照...");
        let runtime_pretty =
            serde_json::to_vec_pretty(&input.runtime_info).unwrap_or_else(|_| b"{}".to_vec());
        let zip_bytes = build_recent_logs_zip(
            &dock_storage::log_dir(),
            &runtime_pretty,
            MAX_UPLOAD_LOG_SESSIONS,
        )?;
        if zip_bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(
                "自动打包的日志压缩包超过 20 MB 上限，请取消勾选或清理日志目录后重试。".into(),
            );
        }
        pending_uploads.push((
            "glide-dock-recent-logs.zip".to_string(),
            "application/zip",
            zip_bytes,
        ));
    }

    let mut seen_paths = HashSet::new();
    for raw_path in &input.extra_files {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() || !seen_paths.insert(trimmed.to_string()) {
            continue;
        }
        if pending_uploads.len() >= MAX_TOTAL_ATTACHMENTS {
            return Err(format!(
                "单次反馈最多附带 {MAX_TOTAL_ATTACHMENTS} 个附件（含自动日志包）。"
            ));
        }
        let path = Path::new(trimmed);
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("无效的附件路径：{trimmed}"))?;
        let mime = mime_for_file_name(&file_name).ok_or_else(|| {
            format!("不支持的附件格式：{file_name}（仅支持 .log/.txt/.json/.zip/.png/.jpg/.webp）")
        })?;
        let meta = fs::metadata(path).map_err(|e| format!("无法读取附件 {file_name}：{e}"))?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(format!("附件无效或为空文件：{file_name}"));
        }
        if meta.len() > MAX_ATTACHMENT_BYTES as u64 {
            return Err(format!("附件 {file_name} 超过 20 MB 上限。"));
        }
        let bytes = fs::read(path).map_err(|e| format!("读取附件 {file_name} 失败：{e}"))?;
        if bytes.is_empty() || bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(format!("附件 {file_name} 体积超出有效范围。"));
        }
        pending_uploads.push((file_name, mime, bytes));
    }

    let mut attachment_ids: Vec<String> = Vec::with_capacity(pending_uploads.len());
    let total_uploads = pending_uploads.len();
    let upload_url = format!("{api_origin}/api/uploads");

    for (idx, (file_name, content_type, bytes)) in pending_uploads.into_iter().enumerate() {
        on_stage(&format!(
            "正在上传附件 ({}/{})：{file_name}...",
            idx + 1,
            total_uploads
        ));
        let upload_res = api_upload_multipart(
            &upload_url,
            api_origin,
            &session.access_token,
            &profile.hwid,
            &file_name,
            content_type,
            &bytes,
        )?;
        let upload_env: ApiEnvelope<UploadAttachmentData> =
            serde_json::from_slice(&upload_res.body)
                .map_err(|e| format!("解析附件上传响应失败：{e}"))?;
        if !(200..300).contains(&upload_res.status) || !upload_env.ok {
            let msg = upload_env.error.and_then(|e| e.message).unwrap_or_else(|| {
                format!("上传附件 {file_name} 失败（HTTP {}）", upload_res.status)
            });
            return Err(msg);
        }
        let data = upload_env
            .data
            .ok_or_else(|| format!("附件 {file_name} 上传返回缺少 attachmentId"))?;
        attachment_ids.push(data.attachment_id);
    }

    on_stage("正在创建反馈工单...");
    let app_version = format!("v{}", profile.app_version.trim_start_matches('v'));
    let os_version: String = profile.os_version.chars().take(80).collect();
    let device_model = if profile.device_model.is_empty() {
        profile.device_name.clone()
    } else {
        profile.device_model.clone()
    };

    let feedback_payload = serde_json::json!({
        "category": input.category,
        "title": input.title.trim(),
        "description": input.description.trim(),
        "appVersion": app_version,
        "osVersion": os_version,
        "diagnosticSummary": input.diagnostic_report,
        "hwid": profile.hwid,
        "deviceModel": device_model,
        "runtimeInfo": input.runtime_info,
        "source": "desktop",
        "attachmentIds": attachment_ids,
    });
    let feedback_bytes =
        serde_json::to_vec(&feedback_payload).map_err(|e| format!("反馈序列化失败：{e}"))?;
    let feedback_url = format!("{api_origin}/api/feedback");
    let feedback_res = api_request_json(
        &ApiHttpRequest {
            method: "POST",
            url: &feedback_url,
            bearer_token: Some(&session.access_token),
            hwid: Some(&profile.hwid),
            json_body: Some(&feedback_bytes),
        },
        api_origin,
    )?;

    let feedback_env: ApiEnvelope<CreateFeedbackData> =
        serde_json::from_slice(&feedback_res.body).map_err(|e| format!("解析反馈结果失败：{e}"))?;
    if !(200..300).contains(&feedback_res.status) || !feedback_env.ok {
        let msg = feedback_env
            .error
            .and_then(|e| e.message)
            .unwrap_or_else(|| format!("提交反馈失败（HTTP {}）", feedback_res.status));
        return Err(msg);
    }
    let item = feedback_env
        .data
        .ok_or_else(|| "服务端未返回工单编号".to_string())?
        .item;

    Ok(FeedbackSubmitResult {
        ticket_code: item.ticket_code,
        ticket_url: format!("{api_origin}/feedback/{}", item.id),
    })
}

fn mime_for_file_name(file_name: &str) -> Option<&'static str> {
    let ext = Path::new(file_name)
        .extension()?
        .to_string_lossy()
        .to_ascii_lowercase();
    match ext.as_str() {
        "log" | "txt" => Some("text/plain"),
        "json" => Some("application/json"),
        "zip" => Some("application/zip"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}
