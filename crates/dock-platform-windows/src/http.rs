//! Shared WinHTTP HTTPS client and SHA-256 verification helpers for release assets.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_URL,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{PCWSTR, w};

use crate::wide;

const HTTP_TIMEOUT_MS: i32 = 10_000;

/// WinHTTP `[resolve, connect, send, receive]` timeout tuple in milliseconds.
pub const HTTP_TIMEOUTS_MS: [i32; 4] = [HTTP_TIMEOUT_MS; 4];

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
    total: u64,
}

fn open_https_stream(url: &str, maximum: usize) -> Result<OpenHttpsStream, String> {
    let (host, path) = split_https_url(url)?;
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
    )?;
    unsafe {
        WinHttpSetTimeouts(
            session.0,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
        )
        .map_err(|error| format!("HTTPS 超时设置失败：{error}"))?;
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
    )?;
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
    )?;
    let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP.to_ne_bytes();
    unsafe {
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy),
        )
        .map_err(|error| format!("无法限制 HTTPS 重定向策略：{error}"))?;
    }
    let headers = if host.eq_ignore_ascii_case("api.github.com") {
        "Accept: application/vnd.github+json\r\nUser-Agent: Glide-Dock\r\nAccept-Encoding: identity\r\n"
    } else if host.eq_ignore_ascii_case("cnb.cool") && !path.contains("/releases/download/") {
        "Accept: text/html\r\nAccept-Encoding: identity\r\n"
    } else {
        "Accept: application/octet-stream, */*\r\nAccept-Encoding: identity\r\n"
    }
    .encode_utf16()
    .collect::<Vec<_>>();
    unsafe {
        WinHttpAddRequestHeaders(
            request.0,
            &headers,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        )
        .map_err(|error| format!("无法设置下载请求头：{error}"))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|error| format!("HTTPS 请求失败：{error}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|error| format!("HTTPS 响应失败：{error}"))?;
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
        .map_err(|error| format!("无法读取 HTTP 状态：{error}"))?;
    }
    if status_code != 200 {
        return Err(format!("服务器返回 HTTP {status_code}"));
    }
    validate_final_url(request.0)?;

    let mut total = 0u32;
    let mut total_bytes = std::mem::size_of::<u32>() as u32;
    let mut total_index = 0u32;
    let total = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut total as *mut u32).cast()),
            &mut total_bytes,
            &mut total_index,
        )
        .map(|()| u64::from(total))
        .unwrap_or(0)
    };
    if total > maximum as u64 {
        return Err("下载文件超过允许大小".into());
    }
    Ok(OpenHttpsStream {
        _session: session,
        _connection: connection,
        request,
        total,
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
    let stream = open_https_stream(url, maximum)?;
    let mut data = Vec::with_capacity((stream.total as usize).min(maximum));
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
        progress(received, stream.total);
    }
    if stream.total > 0 && received != stream.total {
        return Err("下载内容长度与服务器声明不一致".into());
    }
    Ok(data)
}

/// Streams an allowlisted HTTPS resource directly to `dest` without buffering
/// the entire payload in RAM, computing lowercase hex SHA-256 on the fly.
pub fn http_download_to_file_with_progress(
    url: &str,
    dest: &Path,
    maximum: usize,
    mut progress: impl FnMut(u64, u64),
) -> Result<(u64, String), String> {
    let stream = open_https_stream(url, maximum)?;
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| format!("创建下载目录失败：{error}"))?;
    }
    let file = File::create(dest).map_err(|error| format!("创建下载文件失败：{error}"))?;
    let mut writer = BufWriter::new(file);
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut received = 0u64;

    let result = (|| -> Result<(u64, String), String> {
        loop {
            let mut available = 0u32;
            unsafe {
                WinHttpQueryDataAvailable(stream.request.0, &mut available)
                    .map_err(|error| format!("读取下载数据失败：{error}"))?;
            }
            if available == 0 {
                break;
            }
            let mut remaining = available as usize;
            if received.saturating_add(remaining as u64) > maximum as u64 {
                return Err("下载文件超过允许大小".into());
            }
            while remaining > 0 {
                let to_read = remaining.min(buffer.len());
                let mut read = 0u32;
                unsafe {
                    WinHttpReadData(
                        stream.request.0,
                        buffer[..to_read].as_mut_ptr().cast(),
                        to_read as u32,
                        &mut read,
                    )
                    .map_err(|error| format!("读取下载数据失败：{error}"))?;
                }
                if read == 0 {
                    break;
                }
                let slice = &buffer[..read as usize];
                writer
                    .write_all(slice)
                    .map_err(|error| format!("写入下载文件失败：{error}"))?;
                digest.update(slice);
                received += u64::from(read);
                remaining -= read as usize;
                progress(received, stream.total);
            }
        }
        writer
            .flush()
            .map_err(|error| format!("刷新下载文件失败：{error}"))?;
        if stream.total > 0 && received != stream.total {
            return Err("下载内容长度与服务器声明不一致".into());
        }
        Ok((received, hex_lower(&digest.finalize())))
    })();

    if result.is_err() {
        drop(writer);
        let _ = fs::remove_file(dest);
    }
    result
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

fn validate_final_url(request: *mut c_void) -> Result<(), String> {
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
    let url = url.trim_end_matches('\0');
    split_https_url(url).map(|_| ())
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
    fn streaming_download_rejects_disallowed_url_without_creating_file() {
        let dest = crate::test_data_dir().join("glide-dock-http-disallowed-test.bin");
        let _ = fs::remove_file(&dest);
        let err = http_download_to_file_with_progress(
            "https://attacker.invalid/file.exe",
            &dest,
            1024,
            |_, _| {},
        )
        .unwrap_err();
        assert!(!err.is_empty());
        assert!(!dest.exists());
    }
}
