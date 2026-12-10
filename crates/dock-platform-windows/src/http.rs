//! Shared WinHTTP HTTPS client, CNB OpenAPI bearer isolation, HTTP Range resume,
//! and SHA-256 verification helpers for release assets.

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTP_PORT, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_OPTION_URL, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CONTENT_RANGE,
    WINHTTP_QUERY_ETAG, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{PCWSTR, w};

use crate::release::{CNB_CLIENT_READ_TOKEN, ReleaseSource};
use crate::wide;

/// WinHTTP `[resolve, connect, send, receive]` timeout tuple (ms) for fast API/metadata fetches.
pub const METADATA_TIMEOUTS_MS: [i32; 4] = [10_000, 10_000, 15_000, 20_000];

/// WinHTTP `[resolve, connect, send, receive]` timeout tuple (ms) for large binary downloads.
pub const DOWNLOAD_TIMEOUTS_MS: [i32; 4] = [15_000, 15_000, 30_000, 45_000];

const RETRY_BACKOFF_MS: [u64; 3] = [1_000, 2_000, 4_000];

struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn new(handle: *mut c_void, kind: &str) -> Result<Self, String> {
        if handle.is_null() {
            Err(format!("无法创建 HTTPS {kind}"))
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

struct OpenHttpsStream {
    _session: WinHttpHandle,
    _connection: WinHttpHandle,
    request: WinHttpHandle,
    status_code: u32,
    content_length: u64,
    content_range: Option<String>,
    etag: Option<String>,
}

struct TransportError {
    http_status: Option<u32>,
    retryable: bool,
    message: String,
}

impl TransportError {
    fn permanent(message: impl Into<String>) -> Self {
        Self {
            http_status: None,
            retryable: false,
            message: message.into(),
        }
    }

    fn transient(message: impl Into<String>) -> Self {
        Self {
            http_status: None,
            retryable: true,
            message: message.into(),
        }
    }

    fn from_status(status: u32) -> Self {
        Self {
            http_status: Some(status),
            retryable: is_retryable_status(status),
            message: format!("服务器返回 HTTP {status}"),
        }
    }
}

/// Returns `true` when an HTTP status warrants automatic retry or mirror failover.
#[must_use]
pub const fn is_retryable_status(status: u32) -> bool {
    status == 408 || status == 429 || (status >= 500 && status <= 599)
}

fn cnb_api_token() -> String {
    match std::env::var("GLIDE_CNB_API_TOKEN") {
        Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => CNB_CLIENT_READ_TOKEN.to_string(),
    }
}

fn build_request_headers(host: &str, range_start: Option<u64>, if_range: Option<&str>) -> String {
    if host.eq_ignore_ascii_case("api.cnb.cool") {
        // Strictly scope the read-only token to `api.cnb.cool` API queries.
        return format!(
            "Accept: application/vnd.cnb.api+json\r\nAuthorization: Bearer {}\r\nAccept-Encoding: identity\r\n",
            cnb_api_token()
        );
    }
    if host.eq_ignore_ascii_case("api.github.com") {
        return "Accept: application/vnd.github+json\r\nUser-Agent: Glide-Dock\r\nAccept-Encoding: identity\r\n"
            .to_string();
    }
    let mut headers =
        String::from("Accept: application/octet-stream, */*\r\nAccept-Encoding: identity\r\n");
    if let Some(offset) = range_start {
        headers.push_str(&format!("Range: bytes={offset}-\r\n"));
        if let Some(tag) = if_range {
            let sanitized = tag.trim().replace(['\r', '\n'], "");
            if !sanitized.is_empty() {
                headers.push_str(&format!("If-Range: {sanitized}\r\n"));
            }
        }
    }
    headers
}

fn query_header_string(request: *mut c_void, query_flag: u32) -> Option<String> {
    let mut length = 0u32;
    let mut index = 0u32;
    unsafe {
        let _ = WinHttpQueryHeaders(
            request,
            query_flag,
            PCWSTR::null(),
            None,
            &mut length,
            &mut index,
        );
    }
    if !(2..=16 * 1024).contains(&length) {
        return None;
    }
    let mut buffer = vec![0u16; (length as usize).div_ceil(2)];
    let mut index = 0u32;
    unsafe {
        WinHttpQueryHeaders(
            request,
            query_flag,
            PCWSTR::null(),
            Some(buffer.as_mut_ptr().cast()),
            &mut length,
            &mut index,
        )
        .ok()?;
    }
    let used_u16 = (length as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..used_u16]);
    let trimmed = text.trim_end_matches('\0').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn open_https_stream(
    url: &str,
    timeouts: [i32; 4],
    range_start: Option<u64>,
    if_range: Option<&str>,
    allow_partial: bool,
) -> Result<OpenHttpsStream, TransportError> {
    let (host, path) = split_https_url(url).map_err(TransportError::permanent)?;
    let is_cnb_api = host.eq_ignore_ascii_case("api.cnb.cool");
    let agent = wide(&format!("Glide-Dock/{}", env!("CARGO_PKG_VERSION")));
    let host_wide = wide(host);
    let path_wide = wide(path);
    let session = WinHttpHandle::new(
        unsafe {
            WinHttpOpen(
                PCWSTR::from_raw(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        },
        "会话",
    )
    .map_err(TransportError::transient)?;

    unsafe {
        WinHttpSetTimeouts(
            session.0,
            timeouts[0],
            timeouts[1],
            timeouts[2],
            timeouts[3],
        )
        .map_err(|error| TransportError::permanent(format!("HTTPS 超时设置失败：{error}")))?;
    }

    let connection = WinHttpHandle::new(
        unsafe {
            WinHttpConnect(
                session.0,
                PCWSTR::from_raw(host_wide.as_ptr()),
                INTERNET_DEFAULT_HTTPS_PORT,
                0,
            )
        },
        "连接",
    )
    .map_err(TransportError::transient)?;

    let request = WinHttpHandle::new(
        unsafe {
            WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                PCWSTR::from_raw(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        },
        "请求",
    )
    .map_err(TransportError::transient)?;

    let redirect_policy = if is_cnb_api {
        // Never allow redirecting a Bearer-authenticated `api.cnb.cool` request elsewhere.
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER
    } else {
        WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP
    }
    .to_ne_bytes();

    unsafe {
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy),
        )
        .map_err(|error| {
            TransportError::permanent(format!("无法限制 HTTPS 重定向策略：{error}"))
        })?;
    }

    let headers = build_request_headers(host, range_start, if_range)
        .encode_utf16()
        .collect::<Vec<_>>();
    unsafe {
        WinHttpAddRequestHeaders(
            request.0,
            &headers,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        )
        .map_err(|error| TransportError::permanent(format!("无法设置下载请求头：{error}")))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|error| TransportError::transient(format!("HTTPS 请求失败：{error}")))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|error| TransportError::transient(format!("HTTPS 响应失败：{error}")))?;
    }

    let final_url = validate_final_url(request.0).map_err(TransportError::permanent)?;
    if is_cnb_api {
        let (final_host, _) = split_https_url(&final_url).map_err(TransportError::permanent)?;
        if !final_host.eq_ignore_ascii_case("api.cnb.cool") {
            return Err(TransportError::permanent(
                "CNB OpenAPI 不允许跳转到其他域名",
            ));
        }
    }

    let mut status_code = 0u32;
    let mut status_bytes = std::mem::size_of::<u32>() as u32;
    let mut header_index = 0u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_bytes,
            &mut header_index,
        )
        .map_err(|error| TransportError::transient(format!("无法读取 HTTP 状态：{error}")))?;
    }

    let accepted = status_code == 200 || (allow_partial && matches!(status_code, 206 | 416));
    if !accepted {
        return Err(TransportError::from_status(status_code));
    }

    let content_length = query_header_string(request.0, WINHTTP_QUERY_CONTENT_LENGTH)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let content_range = query_header_string(request.0, WINHTTP_QUERY_CONTENT_RANGE);
    let etag = query_header_string(request.0, WINHTTP_QUERY_ETAG);

    Ok(OpenHttpsStream {
        _session: session,
        _connection: connection,
        request,
        status_code,
        content_length,
        content_range,
        etag,
    })
}

/// Fetches an allowlisted HTTPS resource completely into memory up to `maximum` bytes.
pub fn http_get(url: &str, maximum: usize) -> Result<Vec<u8>, String> {
    http_get_with_progress(url, maximum, |_, _| {})
}

/// Fetches an allowlisted HTTPS resource with `(received, total)` progress notifications.
pub fn http_get_with_progress(
    url: &str,
    maximum: usize,
    mut progress: impl FnMut(u64, u64),
) -> Result<Vec<u8>, String> {
    let stream = open_https_stream(url, METADATA_TIMEOUTS_MS, None, None, false)
        .map_err(|error| error.message)?;
    if stream.content_length > maximum as u64 {
        return Err("下载文件超过允许大小".into());
    }
    let mut data = Vec::with_capacity((stream.content_length as usize).min(maximum));
    let mut received = 0u64;
    loop {
        let mut available = 0u32;
        unsafe {
            WinHttpQueryDataAvailable(stream.request.0, &mut available)
                .map_err(|error| format!("读取下载数据失败：{error}"))?;
        }
        if available == 0 {
            break;
        }
        if data.len().saturating_add(available as usize) > maximum {
            return Err("下载文件超过允许大小".into());
        }
        let start = data.len();
        data.resize(start + available as usize, 0);
        let mut read = 0u32;
        unsafe {
            WinHttpReadData(
                stream.request.0,
                data[start..].as_mut_ptr().cast(),
                available,
                &mut read,
            )
            .map_err(|error| format!("读取下载数据失败：{error}"))?;
        }
        data.truncate(start + read as usize);
        received += u64::from(read);
        progress(received, stream.content_length);
    }
    if stream.content_length > 0 && received != stream.content_length {
        return Err("下载内容长度与服务器声明不一致".into());
    }
    Ok(data)
}

/// Request specification for [`http_download_resumable`].
pub struct ResumableDownloadRequest<'a> {
    /// Ordered list of `(ReleaseSource, asset_url)` pointing to byte-identical mirrors.
    pub urls: &'a [(ReleaseSource, String)],
    /// Destination partial/final path on disk (resume state stored in `<dest>.meta.json`).
    pub dest: &'a Path,
    /// Hard upper bound on accepted archive/installer bytes.
    pub maximum_bytes: usize,
    /// Expected exact file byte length when known (`0` if unknown).
    pub expected_bytes: u64,
    /// Expected lowercase hex SHA-256 checksum (mandatory for verified cross-origin resume).
    pub expected_sha256: &'a str,
    /// Optional cooperative cancellation flag.
    pub cancel: Option<&'a AtomicBool>,
}

/// Live transfer metrics emitted by [`http_download_resumable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    /// Active source currently transferring bytes.
    pub source: ReleaseSource,
    /// Total bytes present on disk so far.
    pub received: u64,
    /// Expected total bytes (`0` if server omitted length and caller had no prior size).
    pub total: u64,
    /// Smoothed transfer speed in bytes per second.
    pub bytes_per_sec: u64,
    /// `true` when this transfer resumed from a non-zero local checkpoint.
    pub resumed: bool,
}

/// Completed verified result returned by [`http_download_resumable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumableDownloadOutcome {
    /// Mirror source that completed the transfer.
    pub source: ReleaseSource,
    /// Verified total byte count on disk.
    pub bytes: u64,
    /// Verified lowercase hex SHA-256 digest of the complete file.
    pub sha256: String,
    /// `true` when the file reused previously downloaded bytes.
    pub resumed: bool,
}

/// Failure modes returned by [`http_download_resumable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    /// Download was canceled via `cancel`; partial `.download` and `.meta.json` remain on disk.
    Cancelled,
    /// All mirrors exhausted or verification failed.
    Failed(String),
}

impl DownloadError {
    /// Converts this error into a localized user-facing message.
    #[must_use]
    pub fn into_message(self) -> String {
        match self {
            Self::Cancelled => "已取消下载（已保留断点，下次可继续）。".into(),
            Self::Failed(message) => message,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DownloadResumeMeta {
    expected_bytes: u64,
    expected_sha256: String,
    #[serde(default)]
    etag: Option<String>,
    url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedContentRange {
    start: u64,
    end: u64,
    total: Option<u64>,
}

fn parse_content_range(header: &str) -> Option<ParsedContentRange> {
    let rest = header.trim().strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_str, end_str) = range_part.split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let end = end_str.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    Some(ParsedContentRange { start, end, total })
}

fn resume_meta_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_os_string();
    name.push(".meta.json");
    PathBuf::from(name)
}

fn load_resume_meta(path: &Path) -> Option<DownloadResumeMeta> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save_resume_meta(path: &Path, meta: &DownloadResumeMeta) {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(meta) {
        let _ = fs::write(path, bytes);
    }
}

fn cleanup_download_artifacts(dest: &Path, meta_path: &Path) {
    let _ = fs::remove_file(dest);
    let _ = fs::remove_file(meta_path);
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

fn sleep_interruptible(duration: Duration, cancel: Option<&AtomicBool>) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if is_cancelled(cancel) {
            return false;
        }
        let step = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        if !step.is_zero() {
            thread::sleep(step);
        }
    }
    !is_cancelled(cancel)
}

fn compatible_checkpoint(
    dest: &Path,
    meta_path: &Path,
    expected_bytes: u64,
    expected_sha256: &str,
    current_url: &str,
    maximum_bytes: usize,
) -> (u64, Option<String>) {
    let Ok(file_meta) = fs::metadata(dest) else {
        let _ = fs::remove_file(meta_path);
        return (0, None);
    };
    if !file_meta.is_file() {
        cleanup_download_artifacts(dest, meta_path);
        return (0, None);
    }
    let len = file_meta.len();
    if len == 0 || len > maximum_bytes as u64 {
        cleanup_download_artifacts(dest, meta_path);
        return (0, None);
    }
    let Some(saved) = load_resume_meta(meta_path) else {
        cleanup_download_artifacts(dest, meta_path);
        return (0, None);
    };
    let hash_ok = sha256_matches(&saved.expected_sha256, expected_sha256);
    let size_ok =
        expected_bytes == 0 || saved.expected_bytes == 0 || saved.expected_bytes == expected_bytes;
    let within_expected = expected_bytes == 0 || len <= expected_bytes;
    if !hash_ok || !size_ok || !within_expected {
        cleanup_download_artifacts(dest, meta_path);
        return (0, None);
    }
    // Only send `If-Range` against the exact URL that supplied the ETag; omit on cross-origin failover.
    let if_range = if saved.url == current_url {
        saved.etag
    } else {
        None
    };
    (len, if_range)
}

/// Streams a verified HTTPS resource with HTTP `Range` checkpoints, exponential-backoff
/// retries, cross-origin resume failover, cooperative cancellation, and speed metrics.
pub fn http_download_resumable(
    req: &ResumableDownloadRequest<'_>,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<ResumableDownloadOutcome, DownloadError> {
    if req.urls.is_empty() {
        return Err(DownloadError::Failed("没有可用的下载镜像地址".into()));
    }
    if req.expected_bytes > req.maximum_bytes as u64 {
        return Err(DownloadError::Failed("声明的文件体积超过允许上限".into()));
    }
    if !sha256_matches(req.expected_sha256, req.expected_sha256) {
        return Err(DownloadError::Failed("缺少有效的 SHA-256 校验值".into()));
    }
    if let Some(parent) = req.dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| DownloadError::Failed(format!("创建下载目录失败：{error}")))?;
    }

    let meta_path = resume_meta_path(req.dest);
    let mut source_failures = Vec::new();

    for &(source, ref url) in req.urls {
        if is_cancelled(req.cancel) {
            return Err(DownloadError::Cancelled);
        }

        let mut last_source_error = String::new();
        for (attempt, backoff_ms) in RETRY_BACKOFF_MS
            .iter()
            .copied()
            .map(Some)
            .chain(std::iter::once(None))
            .enumerate()
        {
            let _ = attempt;
            if is_cancelled(req.cancel) {
                return Err(DownloadError::Cancelled);
            }

            let (checkpoint_len, if_range) = compatible_checkpoint(
                req.dest,
                &meta_path,
                req.expected_bytes,
                req.expected_sha256,
                url,
                req.maximum_bytes,
            );
            if req.expected_bytes > 0 && checkpoint_len == req.expected_bytes {
                if let Ok(actual) = file_sha256_hex(req.dest)
                    && sha256_matches(&actual, req.expected_sha256)
                {
                    let _ = fs::remove_file(&meta_path);
                    on_progress(DownloadProgress {
                        source,
                        received: checkpoint_len,
                        total: req.expected_bytes,
                        bytes_per_sec: 0,
                        resumed: true,
                    });
                    return Ok(ResumableDownloadOutcome {
                        source,
                        bytes: checkpoint_len,
                        sha256: actual,
                        resumed: true,
                    });
                }
                cleanup_download_artifacts(req.dest, &meta_path);
            }

            let range_start = (checkpoint_len > 0).then_some(checkpoint_len);
            let attempt_res = run_single_resumable_attempt(
                source,
                url,
                req,
                &meta_path,
                range_start,
                if_range.as_deref(),
                &mut on_progress,
            );

            match attempt_res {
                Ok(outcome) => return Ok(outcome),
                Err(AttemptOutcome::Cancelled) => return Err(DownloadError::Cancelled),
                Err(AttemptOutcome::Failed { retryable, message }) => {
                    last_source_error = message;
                    let Some(delay_ms) = backoff_ms.filter(|_| retryable) else {
                        break;
                    };
                    if !sleep_interruptible(Duration::from_millis(delay_ms), req.cancel) {
                        return Err(DownloadError::Cancelled);
                    }
                }
            }
        }
        source_failures.push(format!("{}：{last_source_error}", source.label()));
    }

    Err(DownloadError::Failed(source_failures.join("；")))
}

enum AttemptOutcome {
    Cancelled,
    Failed { retryable: bool, message: String },
}

impl From<TransportError> for AttemptOutcome {
    fn from(value: TransportError) -> Self {
        let _ = value.http_status;
        Self::Failed {
            retryable: value.retryable,
            message: value.message,
        }
    }
}

fn run_single_resumable_attempt(
    source: ReleaseSource,
    url: &str,
    req: &ResumableDownloadRequest<'_>,
    meta_path: &Path,
    range_start: Option<u64>,
    if_range: Option<&str>,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<ResumableDownloadOutcome, AttemptOutcome> {
    let stream = open_https_stream(url, DOWNLOAD_TIMEOUTS_MS, range_start, if_range, true)?;

    if stream.status_code == 416 {
        if let Ok(file_meta) = fs::metadata(req.dest)
            && req.expected_bytes > 0
            && file_meta.len() == req.expected_bytes
            && let Ok(actual) = file_sha256_hex(req.dest)
            && sha256_matches(&actual, req.expected_sha256)
        {
            let _ = fs::remove_file(meta_path);
            on_progress(DownloadProgress {
                source,
                received: req.expected_bytes,
                total: req.expected_bytes,
                bytes_per_sec: 0,
                resumed: true,
            });
            return Ok(ResumableDownloadOutcome {
                source,
                bytes: req.expected_bytes,
                sha256: actual,
                resumed: true,
            });
        }
        cleanup_download_artifacts(req.dest, meta_path);
        return Err(AttemptOutcome::Failed {
            retryable: true,
            message: "断点范围无效，将重新开始下载".into(),
        });
    }

    let (offset, total_bytes, resumed, mut writer, mut digest) = if stream.status_code == 206 {
        let expected_offset = range_start.unwrap_or(0);
        let parsed = stream
            .content_range
            .as_deref()
            .and_then(parse_content_range)
            .ok_or_else(|| {
                cleanup_download_artifacts(req.dest, meta_path);
                AttemptOutcome::Failed {
                    retryable: true,
                    message: "服务器返回了无效的 Content-Range 头".into(),
                }
            })?;
        if parsed.start != expected_offset {
            cleanup_download_artifacts(req.dest, meta_path);
            return Err(AttemptOutcome::Failed {
                retryable: true,
                message: "服务器返回的断点起始偏移不匹配".into(),
            });
        }
        let total = parsed
            .total
            .or_else(|| {
                (stream.content_length > 0).then(|| expected_offset + stream.content_length)
            })
            .unwrap_or(req.expected_bytes);
        if total > req.maximum_bytes as u64
            || (req.expected_bytes > 0 && total > 0 && total != req.expected_bytes)
        {
            cleanup_download_artifacts(req.dest, meta_path);
            return Err(AttemptOutcome::Failed {
                retryable: false,
                message: "断点续传文件体积与预期不一致".into(),
            });
        }
        let mut file = OpenOptions::new()
            .write(true)
            .open(req.dest)
            .map_err(|error| AttemptOutcome::Failed {
                retryable: false,
                message: format!("打开断点文件失败：{error}"),
            })?;
        file.set_len(expected_offset)
            .and_then(|()| file.seek(SeekFrom::Start(expected_offset)))
            .map_err(|error| {
                cleanup_download_artifacts(req.dest, meta_path);
                AttemptOutcome::Failed {
                    retryable: true,
                    message: format!("定位断点文件失败：{error}"),
                }
            })?;
        (expected_offset, total, true, BufWriter::new(file), None)
    } else {
        let total = if stream.content_length > 0 {
            stream.content_length
        } else {
            req.expected_bytes
        };
        if total > req.maximum_bytes as u64
            || (req.expected_bytes > 0
                && stream.content_length > 0
                && stream.content_length != req.expected_bytes)
        {
            return Err(AttemptOutcome::Failed {
                retryable: false,
                message: "下载文件体积超过限制或与清单不一致".into(),
            });
        }
        let file = File::create(req.dest).map_err(|error| AttemptOutcome::Failed {
            retryable: false,
            message: format!("创建下载文件失败：{error}"),
        })?;
        (0, total, false, BufWriter::new(file), Some(Sha256::new()))
    };

    // Persist resume checkpoint metadata BEFORE streaming so mid-stream drops remain resumable.
    save_resume_meta(
        meta_path,
        &DownloadResumeMeta {
            expected_bytes: if total_bytes > 0 {
                total_bytes
            } else {
                req.expected_bytes
            },
            expected_sha256: req.expected_sha256.to_ascii_lowercase(),
            etag: stream.etag.clone(),
            url: url.to_string(),
        },
    );

    let mut received = offset;
    let mut session_bytes = 0u64;
    let started_at = Instant::now();
    let mut last_emit = Instant::now();
    let mut buffer = vec![0u8; 64 * 1024];

    if resumed {
        on_progress(DownloadProgress {
            source,
            received,
            total: total_bytes,
            bytes_per_sec: 0,
            resumed: true,
        });
    }

    loop {
        if is_cancelled(req.cancel) {
            let _ = writer.flush();
            return Err(AttemptOutcome::Cancelled);
        }

        let mut available = 0u32;
        unsafe { WinHttpQueryDataAvailable(stream.request.0, &mut available) }.map_err(
            |error| {
                let _ = writer.flush();
                AttemptOutcome::Failed {
                    retryable: true,
                    message: format!("读取下载数据失败：{error}"),
                }
            },
        )?;
        if available == 0 {
            break;
        }
        let mut remaining = available as usize;
        if received.saturating_add(remaining as u64) > req.maximum_bytes as u64 {
            drop(writer);
            cleanup_download_artifacts(req.dest, meta_path);
            return Err(AttemptOutcome::Failed {
                retryable: false,
                message: "下载文件超过允许大小".into(),
            });
        }

        while remaining > 0 {
            if is_cancelled(req.cancel) {
                let _ = writer.flush();
                return Err(AttemptOutcome::Cancelled);
            }
            let to_read = remaining.min(buffer.len());
            let mut read = 0u32;
            unsafe {
                WinHttpReadData(
                    stream.request.0,
                    buffer[..to_read].as_mut_ptr().cast(),
                    to_read as u32,
                    &mut read,
                )
            }
            .map_err(|error| {
                let _ = writer.flush();
                AttemptOutcome::Failed {
                    retryable: true,
                    message: format!("读取下载数据失败：{error}"),
                }
            })?;
            if read == 0 {
                break;
            }
            let slice = &buffer[..read as usize];
            writer
                .write_all(slice)
                .map_err(|error| AttemptOutcome::Failed {
                    retryable: false,
                    message: format!("写入下载文件失败：{error}"),
                })?;
            if let Some(hasher) = digest.as_mut() {
                hasher.update(slice);
            }
            received += u64::from(read);
            session_bytes += u64::from(read);
            remaining -= read as usize;

            let now = Instant::now();
            if now.duration_since(last_emit) >= Duration::from_millis(100)
                || (total_bytes > 0 && received >= total_bytes)
            {
                let elapsed = now.duration_since(started_at).as_secs_f64();
                let bytes_per_sec = if elapsed >= 0.05 {
                    (session_bytes as f64 / elapsed) as u64
                } else {
                    0
                };
                last_emit = now;
                on_progress(DownloadProgress {
                    source,
                    received,
                    total: total_bytes,
                    bytes_per_sec,
                    resumed,
                });
            }
        }
    }

    writer.flush().map_err(|error| AttemptOutcome::Failed {
        retryable: false,
        message: format!("刷新下载文件失败：{error}"),
    })?;
    drop(writer);

    let expected_end = if total_bytes > 0 {
        total_bytes
    } else {
        req.expected_bytes
    };
    if expected_end > 0 && received != expected_end {
        return Err(AttemptOutcome::Failed {
            retryable: true,
            message: format!("下载未完成（已接收 {received} / {expected_end} 字节）"),
        });
    }

    let actual_sha256 = match digest {
        Some(hasher) => hex_lower(&hasher.finalize()),
        None => file_sha256_hex(req.dest).map_err(|error| AttemptOutcome::Failed {
            retryable: false,
            message: format!("计算文件校验值失败：{error}"),
        })?,
    };
    if !sha256_matches(&actual_sha256, req.expected_sha256) {
        cleanup_download_artifacts(req.dest, meta_path);
        return Err(AttemptOutcome::Failed {
            retryable: false,
            message: "下载文件 SHA-256 校验不匹配".into(),
        });
    }

    let _ = fs::remove_file(meta_path);
    Ok(ResumableDownloadOutcome {
        source,
        bytes: received,
        sha256: actual_sha256,
        resumed,
    })
}

/// Validates and splits an allowlisted HTTPS release URL into `(host, path_and_query)`.
pub fn split_https_url(url: &str) -> Result<(&str, &str), String> {
    let remainder = url
        .strip_prefix("https://")
        .ok_or_else(|| "只允许 HTTPS 下载源".to_string())?;
    let (host, path) = remainder
        .split_once('/')
        .ok_or_else(|| "下载地址无效".to_string())?;
    if !is_allowed_host(host)
        || path.contains('#')
        || path.contains(' ')
        || path.chars().any(char::is_control)
    {
        return Err("下载地址不在允许的发布域名中".into());
    }
    Ok((host, &remainder[host.len()..]))
}

/// `true` for a plain DNS name: ASCII letters, digits, `-` and single dots.
/// Rejects userinfo (`@`), ports (`:`), whitespace and empty labels so a URL
/// cannot smuggle a different authority past the allowlist.
fn is_valid_dns_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && !host.contains("..")
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
}

/// Returns `true` when `host` is an official GitHub / CNB release or object CDN domain.
#[must_use]
pub fn is_allowed_host(host: &str) -> bool {
    if !is_valid_dns_host(host) {
        return false;
    }
    let host = host.to_ascii_lowercase();
    matches!(
        host.as_str(),
        "api.github.com"
            | "github.com"
            | "api.cnb.cool"
            | "cnb.cool"
            | "release-assets.githubusercontent.com"
            | "objects.githubusercontent.com"
            | "asset.cnb.cool"
            | "cdn.cnb.cool"
            | "assets.cnb.cool"
            | "download.cnb.cool"
            | "cnbcdn.com"
    ) || host.ends_with(".cnb.cool")
        || host.ends_with(".cnbcdn.com")
        || host.ends_with(".githubusercontent.com")
}

const API_MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Request specification for official Glide-Dock homepage API calls.
pub struct ApiHttpRequest<'a> {
    /// HTTP method (`"GET"`, `"POST"`, `"DELETE"`, etc.).
    pub method: &'a str,
    /// Full request URL matching `allowed_origin`.
    pub url: &'a str,
    /// Optional desktop Bearer token (`Authorization: Bearer <token>`).
    pub bearer_token: Option<&'a str>,
    /// Optional lowercase 64-char HWID sent via `X-Glide-Hwid`.
    pub hwid: Option<&'a str>,
    /// Optional UTF-8 JSON payload.
    pub json_body: Option<&'a [u8]>,
}

/// Response returned by [`api_request_json`].
#[derive(Debug, Clone)]
pub struct ApiHttpResponse {
    /// HTTP status code (`200`, `201`, `401`, etc.).
    pub status: u32,
    /// Raw UTF-8 response body bytes.
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEndpoint {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_origin_spec(raw_origin: &str) -> Result<(bool, String, u16), String> {
    let trimmed = raw_origin.trim().trim_end_matches('/');
    let (https, rest) = if let Some(after) = trimmed.strip_prefix("https://") {
        (true, after)
    } else if let Some(after) = trimmed.strip_prefix("http://") {
        (false, after)
    } else {
        return Err("API 源站必须包含协议头".into());
    };
    if rest.is_empty() || rest.contains('/') || rest.contains('@') || rest.contains('?') {
        return Err("无效的 API 源站格式".into());
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) => {
            let port_num = p
                .parse::<u16>()
                .map_err(|_| "无效的 API 端口号".to_string())?;
            (h, port_num)
        }
        None => (
            rest,
            if https {
                INTERNET_DEFAULT_HTTPS_PORT
            } else {
                INTERNET_DEFAULT_HTTP_PORT
            },
        ),
    };
    if !is_valid_dns_host(host) {
        return Err("无效的 API 域名".into());
    }
    if !https && !is_loopback_host(host) {
        return Err("非回环地址禁止使用明文 HTTP".into());
    }
    Ok((https, host.to_ascii_lowercase(), port))
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("127.0.0.1") || host.eq_ignore_ascii_case("localhost")
}

fn parse_api_url(url: &str, allowed_origin: &str) -> Result<ParsedEndpoint, String> {
    let (expected_https, expected_host, expected_port) = parse_origin_spec(allowed_origin)?;
    let (https, rest) = if let Some(after) = url.strip_prefix("https://") {
        (true, after)
    } else if let Some(after) = url.strip_prefix("http://") {
        (false, after)
    } else {
        return Err("API 请求缺少有效协议".into());
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.contains('@')
        || path.contains('#')
        || path.contains(' ')
        || path.chars().any(char::is_control)
    {
        return Err("API 请求地址格式非法".into());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => {
            let port_num = p.parse::<u16>().map_err(|_| "API 端口非法".to_string())?;
            (h, port_num)
        }
        None => (
            authority,
            if https {
                INTERNET_DEFAULT_HTTPS_PORT
            } else {
                INTERNET_DEFAULT_HTTP_PORT
            },
        ),
    };
    if !is_valid_dns_host(host) {
        return Err("API 主机名非法".into());
    }
    if https != expected_https
        || !host.eq_ignore_ascii_case(&expected_host)
        || port != expected_port
    {
        return Err("API 请求目标与配置的官方源站不一致".into());
    }
    Ok(ParsedEndpoint {
        https,
        host: host.to_ascii_lowercase(),
        port,
        path: path.to_string(),
    })
}

fn parse_presigned_r2_url(_url: &str) -> Result<ParsedEndpoint, String> {
    unreachable!("direct presigned R2 uploads removed")
}

/// Formats multipart headers for `api_upload_multipart`.
fn build_multipart_body(
    boundary: &str,
    field_name: &str,
    file_name: &str,
    content_type: &str,
    bytes: &[u8],
) -> Vec<u8> {
    let safe_name = file_name
        .replace(['\r', '\n', '"', '\\'], "_")
        .trim()
        .to_string();
    let safe_name = if safe_name.is_empty() {
        "attachment.log"
    } else {
        safe_name.as_str()
    };
    let safe_ct = content_type.trim().replace(['\r', '\n'], "");
    let safe_ct = if safe_ct.is_empty() {
        "application/octet-stream"
    } else {
        safe_ct.as_str()
    };

    let header = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{field_name}\"; filename=\"{safe_name}\"\r\nContent-Type: {safe_ct}\r\n\r\n"
    );
    let footer = format!("\r\n--{boundary}--\r\n");
    let mut body = Vec::with_capacity(header.len() + bytes.len() + footer.len());
    body.extend_from_slice(header.as_bytes());
    body.extend_from_slice(bytes);
    body.extend_from_slice(footer.as_bytes());
    body
}

fn format_api_headers(req: &ApiHttpRequest<'_>) -> String {
    let mut headers = String::from("Accept: application/json\r\nAccept-Encoding: identity\r\n");
    if req.json_body.is_some() {
        headers.push_str("Content-Type: application/json; charset=utf-8\r\n");
    }
    if let Some(token) = req.bearer_token {
        let clean = token.trim().replace(['\r', '\n'], "");
        if !clean.is_empty() {
            headers.push_str(&format!("Authorization: Bearer {clean}\r\n"));
        }
    }
    if let Some(hwid) = req.hwid {
        let clean = hwid.trim().replace(['\r', '\n'], "");
        if !clean.is_empty() {
            headers.push_str(&format!("X-Glide-Hwid: {clean}\r\n"));
        }
    }
    headers
}

/// Executes an API request locked strictly to `allowed_origin` with redirects disabled.
pub fn api_request_json(
    req: &ApiHttpRequest<'_>,
    allowed_origin: &str,
) -> Result<ApiHttpResponse, String> {
    let endpoint = parse_api_url(req.url, allowed_origin)?;
    let agent = wide(&format!("Glide-Dock/{}", env!("CARGO_PKG_VERSION")));
    let host_wide = wide(&endpoint.host);
    let method_wide = wide(req.method);
    let path_wide = wide(&endpoint.path);

    let session = WinHttpHandle::new(
        unsafe {
            WinHttpOpen(
                PCWSTR::from_raw(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        },
        "API 会话",
    )?;

    unsafe {
        WinHttpSetTimeouts(
            session.0,
            METADATA_TIMEOUTS_MS[0],
            METADATA_TIMEOUTS_MS[1],
            METADATA_TIMEOUTS_MS[2],
            METADATA_TIMEOUTS_MS[3],
        )
        .map_err(|error| format!("API 超时设置失败：{error}"))?;
    }

    let connection = WinHttpHandle::new(
        unsafe {
            WinHttpConnect(
                session.0,
                PCWSTR::from_raw(host_wide.as_ptr()),
                endpoint.port,
                0,
            )
        },
        "API 连接",
    )?;

    let flags = if endpoint.https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request = WinHttpHandle::new(
        unsafe {
            WinHttpOpenRequest(
                connection.0,
                PCWSTR::from_raw(method_wide.as_ptr()),
                PCWSTR::from_raw(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        },
        "API 请求",
    )?;

    let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
    unsafe {
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy),
        )
        .map_err(|error| format!("无法禁用 API 重定向：{error}"))?;
    }

    let headers = format_api_headers(req).encode_utf16().collect::<Vec<_>>();
    let body_slice = req.json_body.unwrap_or(&[]);
    let body_len = u32::try_from(body_slice.len()).map_err(|_| "请求体过大".to_string())?;
    let body_ptr = (!body_slice.is_empty()).then_some(body_slice.as_ptr().cast());

    unsafe {
        WinHttpAddRequestHeaders(
            request.0,
            &headers,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        )
        .map_err(|error| format!("设置 API 请求头失败：{error}"))?;
        WinHttpSendRequest(request.0, None, body_ptr, body_len, body_len, 0)
            .map_err(|error| format!("发送 API 请求失败：{error}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|error| format!("接收 API 响应失败：{error}"))?;
    }

    let mut status = 0u32;
    let mut status_bytes = std::mem::size_of::<u32>() as u32;
    let mut header_index = 0u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut status_bytes,
            &mut header_index,
        )
        .map_err(|error| format!("读取 API 状态码失败：{error}"))?;
    }

    let mut data = Vec::new();
    loop {
        let mut available = 0u32;
        unsafe {
            WinHttpQueryDataAvailable(request.0, &mut available)
                .map_err(|error| format!("读取 API 响应失败：{error}"))?;
        }
        if available == 0 {
            break;
        }
        if data.len().saturating_add(available as usize) > API_MAX_RESPONSE_BYTES {
            return Err("API 响应体超过限制".into());
        }
        let start = data.len();
        data.resize(start + available as usize, 0);
        let mut read = 0u32;
        unsafe {
            WinHttpReadData(
                request.0,
                data[start..].as_mut_ptr().cast(),
                available,
                &mut read,
            )
            .map_err(|error| format!("读取 API 响应失败：{error}"))?;
        }
        data.truncate(start + read as usize);
    }

    Ok(ApiHttpResponse { status, body: data })
}

/// Uploads a single file field (`file`) to `allowed_origin` using `multipart/form-data`.
#[allow(clippy::too_many_arguments)]
pub fn api_upload_multipart(
    url: &str,
    allowed_origin: &str,
    bearer_token: &str,
    hwid: &str,
    file_name: &str,
    content_type: &str,
    bytes: &[u8],
) -> Result<ApiHttpResponse, String> {
    let _ = parse_presigned_r2_url;
    let endpoint = parse_api_url(url, allowed_origin)?;
    let agent = wide(&format!("Glide-Dock/{}", env!("CARGO_PKG_VERSION")));
    let host_wide = wide(&endpoint.host);
    let path_wide = wide(&endpoint.path);

    let rand_bytes = crate::dpapi::random_bytes(12)?;
    let boundary = format!("----GlideDockBoundary{}", hex_lower(&rand_bytes));
    let body = build_multipart_body(&boundary, "file", file_name, content_type, bytes);
    let body_len = u32::try_from(body.len()).map_err(|_| "附件体积过大".to_string())?;

    let session = WinHttpHandle::new(
        unsafe {
            WinHttpOpen(
                PCWSTR::from_raw(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        },
        "上传会话",
    )?;

    unsafe {
        WinHttpSetTimeouts(
            session.0,
            DOWNLOAD_TIMEOUTS_MS[0],
            DOWNLOAD_TIMEOUTS_MS[1],
            DOWNLOAD_TIMEOUTS_MS[2],
            DOWNLOAD_TIMEOUTS_MS[3],
        )
        .map_err(|error| format!("上传超时设置失败：{error}"))?;
    }

    let connection = WinHttpHandle::new(
        unsafe {
            WinHttpConnect(
                session.0,
                PCWSTR::from_raw(host_wide.as_ptr()),
                endpoint.port,
                0,
            )
        },
        "上传连接",
    )?;

    let flags = if endpoint.https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request = WinHttpHandle::new(
        unsafe {
            WinHttpOpenRequest(
                connection.0,
                w!("POST"),
                PCWSTR::from_raw(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        },
        "上传请求",
    )?;

    let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
    unsafe {
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy),
        )
        .map_err(|error| format!("无法禁用上传重定向：{error}"))?;
    }

    let safe_token = bearer_token.trim().replace(['\r', '\n'], "");
    let safe_hwid = hwid.trim().replace(['\r', '\n'], "");
    let mut header_str = format!("Content-Type: multipart/form-data; boundary={boundary}\r\n");
    if !safe_token.is_empty() {
        header_str.push_str(&format!("Authorization: Bearer {safe_token}\r\n"));
    }
    if !safe_hwid.is_empty() {
        header_str.push_str(&format!("X-Glide-Hwid: {safe_hwid}\r\n"));
    }
    let headers = header_str.encode_utf16().collect::<Vec<_>>();
    let body_ptr = (!body.is_empty()).then_some(body.as_ptr().cast());

    unsafe {
        WinHttpAddRequestHeaders(
            request.0,
            &headers,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        )
        .map_err(|error| format!("设置上传请求头失败：{error}"))?;
        WinHttpSendRequest(request.0, None, body_ptr, body_len, body_len, 0)
            .map_err(|error| format!("发送上传请求失败：{error}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|error| format!("接收上传响应失败：{error}"))?;
    }

    let mut status = 0u32;
    let mut status_bytes = std::mem::size_of::<u32>() as u32;
    let mut header_index = 0u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut status_bytes,
            &mut header_index,
        )
        .map_err(|error| format!("读取上传状态码失败：{error}"))?;
    }

    let mut data = Vec::new();
    loop {
        let mut available = 0u32;
        unsafe {
            WinHttpQueryDataAvailable(request.0, &mut available)
                .map_err(|error| format!("读取上传响应失败：{error}"))?;
        }
        if available == 0 {
            break;
        }
        if data.len().saturating_add(available as usize) > API_MAX_RESPONSE_BYTES {
            return Err("上传响应体超过限制".into());
        }
        let start = data.len();
        data.resize(start + available as usize, 0);
        let mut read = 0u32;
        unsafe {
            WinHttpReadData(
                request.0,
                data[start..].as_mut_ptr().cast(),
                available,
                &mut read,
            )
            .map_err(|error| format!("读取上传响应失败：{error}"))?;
        }
        data.truncate(start + read as usize);
    }

    Ok(ApiHttpResponse { status, body: data })
}

fn validate_final_url(request: *mut c_void) -> Result<String, String> {
    let mut length = 0u32;
    unsafe {
        let _ = WinHttpQueryOption(request, WINHTTP_OPTION_URL, None, &mut length);
    }
    if !(4..=32 * 1024).contains(&length) {
        return Err("无法验证 HTTPS 下载的最终地址".into());
    }
    let mut buffer = vec![0u16; (length as usize).div_ceil(2)];
    unsafe {
        WinHttpQueryOption(
            request,
            WINHTTP_OPTION_URL,
            Some(buffer.as_mut_ptr().cast()),
            &mut length,
        )
        .map_err(|_| "无法验证 HTTPS 下载的最终地址".to_string())?;
    }
    let url = String::from_utf16_lossy(&buffer);
    let url = url.trim_end_matches('\0').to_string();
    split_https_url(&url)?;
    Ok(url)
}

/// Computes the lowercase hex SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

/// Computes the lowercase hex SHA-256 digest of a file on disk.
pub fn file_sha256_hex(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex_lower(&digest.finalize()))
}

/// Constant-format case-insensitive comparison of two 64-character SHA-256 hex strings.
#[must_use]
pub fn sha256_matches(actual: &str, expected: &str) -> bool {
    actual.len() == 64
        && expected.len() == 64
        && actual.bytes().all(|byte| byte.is_ascii_hexdigit())
        && expected.bytes().all(|byte| byte.is_ascii_hexdigit())
        && actual.eq_ignore_ascii_case(expected)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_cnb_and_github_redirect_asset_domains() {
        assert_eq!(
            split_https_url("https://asset.cnb.cool/assets/t/3ejv11a83qzRQhXeEiJWVfrdgoP").unwrap(),
            ("asset.cnb.cool", "/assets/t/3ejv11a83qzRQhXeEiJWVfrdgoP")
        );
        assert!(is_allowed_host("asset.cnb.cool"));
        assert!(is_allowed_host("assets.cnb.cool"));
        assert!(is_allowed_host("cdn.cnb.cool"));
        assert!(is_allowed_host("sub.cnbcdn.com"));
        assert!(is_allowed_host("objects.githubusercontent.com"));
        assert!(!is_allowed_host("evil-cnb.cool"));
        assert!(!is_allowed_host("attacker.invalid"));
    }

    #[test]
    fn host_matching_is_case_insensitive_and_rejects_authority_tricks() {
        assert!(is_allowed_host("GitHub.COM"));
        for url in [
            "https://github.com@evil.example/x",
            "https://evil.example@github.com/x",
            "https://github.com:8443/x",
            "https://github..com/x",
            "https://.github.com/x",
            "https://github.com./x",
            "https://github.com/a b",
            "https://github.com/a\u{7}b",
            "http://github.com/x",
        ] {
            assert!(split_https_url(url).is_err(), "{url} must be rejected");
        }
        assert!(split_https_url("https://github.com/a/b?c=d").is_ok());
    }

    #[test]
    fn bearer_header_only_targets_cnb_openapi_host() {
        let cnb_api = build_request_headers("api.cnb.cool", None, None);
        assert!(cnb_api.contains("Authorization: Bearer "));
        assert!(cnb_api.contains("Accept: application/vnd.cnb.api+json"));

        for download_host in [
            "cnb.cool",
            "asset.cnb.cool",
            "github.com",
            "release-assets.githubusercontent.com",
            "api.github.com",
        ] {
            let hdrs = build_request_headers(download_host, Some(1024), Some("\"etag-1\""));
            assert!(
                !hdrs.contains("Authorization:"),
                "bearer token must never be sent to {download_host}"
            );
        }

        let range_hdrs = build_request_headers("asset.cnb.cool", Some(4096), Some("\"abc\""));
        assert!(range_hdrs.contains("Range: bytes=4096-"));
        assert!(range_hdrs.contains("If-Range: \"abc\""));
    }

    #[test]
    fn parses_content_range_headers_strictly() {
        assert_eq!(
            parse_content_range("bytes 100-199/500"),
            Some(ParsedContentRange {
                start: 100,
                end: 199,
                total: Some(500),
            })
        );
        assert_eq!(
            parse_content_range("bytes 0-10/*"),
            Some(ParsedContentRange {
                start: 0,
                end: 10,
                total: None,
            })
        );
        assert!(parse_content_range("bytes 200-100/500").is_none());
        assert!(parse_content_range("items 0-5/10").is_none());
    }

    #[test]
    fn checkpoint_matches_same_origin_and_omits_if_range_across_origins() {
        let dir = crate::test_data_dir().join("glide-dock-checkpoint-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("setup.exe.download");
        let meta = resume_meta_path(&dest);
        let expected_hash = "b".repeat(64);
        fs::write(&dest, vec![7u8; 256]).unwrap();
        save_resume_meta(
            &meta,
            &DownloadResumeMeta {
                expected_bytes: 1024,
                expected_sha256: expected_hash.clone(),
                etag: Some("\"etag-v1\"".into()),
                url: "https://cnb.cool/won114514/Glide-Dock/-/releases/download/v1.0.0/setup.exe"
                    .into(),
            },
        );

        let (offset_same, if_range_same) = compatible_checkpoint(
            &dest,
            &meta,
            1024,
            &expected_hash,
            "https://cnb.cool/won114514/Glide-Dock/-/releases/download/v1.0.0/setup.exe",
            10_000,
        );
        assert_eq!(offset_same, 256);
        assert_eq!(if_range_same.as_deref(), Some("\"etag-v1\""));

        let (offset_cross, if_range_cross) = compatible_checkpoint(
            &dest,
            &meta,
            1024,
            &expected_hash,
            "https://github.com/won114514/Glide-Dock/releases/download/v1.0.0/setup.exe",
            10_000,
        );
        assert_eq!(offset_cross, 256);
        assert_eq!(if_range_cross, None);

        // Hash mismatch clears checkpoint cleanly.
        let (offset_mismatch, _) = compatible_checkpoint(
            &dest,
            &meta,
            1024,
            &"c".repeat(64),
            "https://cnb.cool/won114514/Glide-Dock/-/releases/download/v1.0.0/setup.exe",
            10_000,
        );
        assert_eq!(offset_mismatch, 0);
        assert!(!dest.exists());
        assert!(!meta.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resumable_download_hits_verified_complete_cache_and_rejects_disallowed_url() {
        let dir = crate::test_data_dir().join("glide-dock-resume-hit-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("pack.zip.download");
        let meta = resume_meta_path(&dest);
        let payload = b"already-downloaded-verified-payload";
        let expected_hash = sha256_hex(payload);
        fs::write(&dest, payload).unwrap();
        save_resume_meta(
            &meta,
            &DownloadResumeMeta {
                expected_bytes: payload.len() as u64,
                expected_sha256: expected_hash.clone(),
                etag: None,
                url: "https://cnb.cool/won114514/fonts/-/releases/download/v1.0.0/pack.zip".into(),
            },
        );

        let mut progress_hits = 0usize;
        let outcome = http_download_resumable(
            &ResumableDownloadRequest {
                urls: &[(
                    ReleaseSource::Cnb,
                    "https://cnb.cool/won114514/fonts/-/releases/download/v1.0.0/pack.zip".into(),
                )],
                dest: &dest,
                maximum_bytes: 1024 * 1024,
                expected_bytes: payload.len() as u64,
                expected_sha256: &expected_hash,
                cancel: None,
            },
            |p| {
                progress_hits += 1;
                assert!(p.resumed);
            },
        )
        .unwrap();
        assert!(outcome.resumed);
        assert_eq!(outcome.bytes, payload.len() as u64);
        assert!(!meta.exists());
        assert_eq!(progress_hits, 1);

        let bad_dest = dir.join("disallowed.bin");
        let err = http_download_resumable(
            &ResumableDownloadRequest {
                urls: &[(
                    ReleaseSource::Cnb,
                    "https://attacker.invalid/file.exe".into(),
                )],
                dest: &bad_dest,
                maximum_bytes: 1024,
                expected_bytes: 0,
                expected_sha256: &expected_hash,
                cancel: None,
            },
            |_| {},
        )
        .unwrap_err();
        assert!(!err.into_message().is_empty());
        assert!(!bad_dest.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retry_status_classification_and_cancel_handling() {
        assert!(is_retryable_status(429));
        assert!(is_retryable_status(503));
        assert!(!is_retryable_status(404));
        assert!(!is_retryable_status(403));

        let dir = crate::test_data_dir().join("glide-dock-cancel-test");
        let _ = fs::remove_dir_all(&dir);
        let cancel = AtomicBool::new(true);
        let err = http_download_resumable(
            &ResumableDownloadRequest {
                urls: &[(
                    ReleaseSource::Cnb,
                    "https://cnb.cool/won114514/fonts/-/releases/download/v1.0.0/pack.zip".into(),
                )],
                dest: &dir.join("x.zip.download"),
                maximum_bytes: 1024,
                expected_bytes: 512,
                expected_sha256: &"d".repeat(64),
                cancel: Some(&cancel),
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err, DownloadError::Cancelled);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn api_url_guards_reject_mismatched_origins() {
        let ep = parse_api_url(
            "https://dock.xiaowon.cn/api/uploads",
            "https://dock.xiaowon.cn",
        )
        .unwrap();
        assert!(ep.https);
        assert_eq!(ep.host, "dock.xiaowon.cn");
        assert_eq!(ep.port, 443);

        let local = parse_api_url(
            "http://127.0.0.1:3000/api/auth/desktop/init",
            "http://127.0.0.1:3000",
        )
        .unwrap();
        assert!(!local.https);
        assert_eq!(local.port, 3000);

        assert!(
            parse_api_url(
                "https://evil.example/api/uploads",
                "https://dock.xiaowon.cn",
            )
            .is_err()
        );
        assert!(
            parse_origin_spec("http://dock.xiaowon.cn").is_err(),
            "plaintext http must be blocked for non-loopback origins"
        );

        let hdrs = format_api_headers(&ApiHttpRequest {
            method: "POST",
            url: "https://dock.xiaowon.cn/api/feedback",
            bearer_token: Some("gdd_secret"),
            hwid: Some("abcd"),
            json_body: Some(b"{}"),
        });
        assert!(hdrs.contains("Authorization: Bearer gdd_secret"));
        assert!(hdrs.contains("X-Glide-Hwid: abcd"));
    }

    #[test]
    fn builds_valid_multipart_upload_body() {
        let body = build_multipart_body(
            "----BoundaryTest",
            "file",
            "glide\"test.log",
            "text/plain",
            b"hello-log",
        );
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with("------BoundaryTest\r\n"));
        assert!(text.contains("name=\"file\"; filename=\"glide_test.log\""));
        assert!(text.contains("Content-Type: text/plain\r\n\r\nhello-log\r\n"));
        assert!(text.ends_with("------BoundaryTest--\r\n"));
    }
}
