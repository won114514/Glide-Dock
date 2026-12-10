//! Desktop PKCE authorization, local loopback HTTP callback server,
//! and DPAPI-encrypted session token storage.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use dock_platform_windows::http::{ApiHttpRequest, api_request_json};
use dock_platform_windows::{
    DeviceProfile, generate_pkce_pair, open_path, protect_current_user, unprotect_current_user,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredUser {
    pub(super) id: String,
    pub(super) email: String,
    #[serde(rename = "displayName")]
    pub(super) display_name: String,
    pub(super) role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredAuthSession {
    pub(super) access_token: String,
    pub(super) expires_at: String,
    pub(super) hwid: String,
    pub(super) device_id: String,
    pub(super) user: StoredUser,
}

pub(super) struct PendingPkceAuth {
    pub(super) code_verifier: String,
    pub(super) hwid: String,
    pub(super) cancel: Arc<AtomicBool>,
}

#[derive(Deserialize)]
struct ApiEnvelope<T> {
    ok: bool,
    data: Option<T>,
    error: Option<ApiErrorPayload>,
}

#[derive(Deserialize)]
struct ApiErrorPayload {
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitAuthData {
    authorize_url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenExchangeData {
    access_token: String,
    expires_at: String,
    user: StoredUser,
    device: TokenDeviceData,
}

#[derive(Deserialize)]
struct TokenDeviceData {
    id: String,
    hwid: String,
}

#[derive(Deserialize)]
struct SessionVerifyData {
    user: StoredUser,
}

pub(super) fn load_session(path: &Path, expected_hwid: &str) -> Option<StoredAuthSession> {
    let encrypted = fs::read(path).ok()?;
    let decrypted = unprotect_current_user(&encrypted).ok()?;
    let session: StoredAuthSession = serde_json::from_slice(&decrypted).ok()?;
    if session.access_token.is_empty() || session.hwid != expected_hwid {
        return None;
    }
    Some(session)
}

pub(super) fn save_session(path: &Path, session: &StoredAuthSession) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("创建凭证目录失败：{e}"))?;
    }
    let json = serde_json::to_vec(session).map_err(|e| format!("序列化凭证失败：{e}"))?;
    let encrypted = protect_current_user(&json)?;
    fs::write(path, encrypted).map_err(|e| format!("写入本地凭证失败：{e}"))?;
    Ok(())
}

pub(super) fn clear_session(path: &Path) {
    let _ = fs::remove_file(path);
}

pub(super) fn verify_session_with_server(
    api_origin: &str,
    session: &StoredAuthSession,
) -> Result<Option<StoredUser>, String> {
    let url = format!("{api_origin}/api/auth/desktop/session");
    let res = api_request_json(
        &ApiHttpRequest {
            method: "GET",
            url: &url,
            bearer_token: Some(&session.access_token),
            hwid: Some(&session.hwid),
            json_body: None,
        },
        api_origin,
    )?;

    if res.status == 401 || res.status == 403 {
        return Ok(None);
    }
    if !(200..300).contains(&res.status) {
        return Err(format!("会话验证返回 HTTP {}", res.status));
    }

    let env: ApiEnvelope<SessionVerifyData> =
        serde_json::from_slice(&res.body).map_err(|e| format!("解析会话响应失败：{e}"))?;
    if !env.ok {
        return Ok(None);
    }
    Ok(env.data.map(|d| d.user))
}

pub(super) fn revoke_session_on_server(api_origin: &str, session: &StoredAuthSession) {
    let url = format!("{api_origin}/api/auth/desktop/logout");
    let _ = api_request_json(
        &ApiHttpRequest {
            method: "POST",
            url: &url,
            bearer_token: Some(&session.access_token),
            hwid: Some(&session.hwid),
            json_body: None,
        },
        api_origin,
    );
}

pub(super) fn begin_browser_auth(
    api_origin: &str,
    profile: &DeviceProfile,
    on_loopback_code: impl FnOnce(Result<(String, String), String>) + Send + 'static,
) -> Result<PendingPkceAuth, String> {
    let (code_verifier, code_challenge, state) = generate_pkce_pair()?;
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .map_err(|e| format!("启动本地授权回调监听失败：{e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取本地回调端口失败：{e}"))?
        .port();
    let _ = listener.set_nonblocking(true);

    let init_payload = serde_json::json!({
        "codeChallenge": code_challenge,
        "codeChallengeMethod": "S256",
        "state": state,
        "redirectPort": port,
        "device": profile,
    });
    let body_bytes =
        serde_json::to_vec(&init_payload).map_err(|e| format!("构造授权请求失败：{e}"))?;
    let init_url = format!("{api_origin}/api/auth/desktop/init");
    let res = api_request_json(
        &ApiHttpRequest {
            method: "POST",
            url: &init_url,
            bearer_token: None,
            hwid: Some(&profile.hwid),
            json_body: Some(&body_bytes),
        },
        api_origin,
    )?;

    let env: ApiEnvelope<InitAuthData> =
        serde_json::from_slice(&res.body).map_err(|e| format!("解析授权响应失败：{e}"))?;
    if !(200..300).contains(&res.status) || !env.ok {
        let msg = env
            .error
            .and_then(|e| e.message)
            .unwrap_or_else(|| format!("创建授权请求失败（HTTP {}）", res.status));
        return Err(msg);
    }
    let data = env.data.ok_or_else(|| "授权响应缺少跳转链接".to_string())?;

    let cancel = Arc::new(AtomicBool::new(false));
    let thread_cancel = Arc::clone(&cancel);
    let expected_state = state.clone();

    thread::Builder::new()
        .name("glide-auth-loopback".into())
        .spawn(move || {
            let outcome = wait_for_loopback_callback(listener, &expected_state, &thread_cancel);
            on_loopback_code(outcome);
        })
        .map_err(|e| format!("无法启动本地回调线程：{e}"))?;

    open_path(&data.authorize_url).map_err(|e| format!("无法打开浏览器授权页：{e}"))?;

    Ok(PendingPkceAuth {
        code_verifier,
        hwid: profile.hwid.clone(),
        cancel,
    })
}

pub(super) fn exchange_code_for_session(
    api_origin: &str,
    code: &str,
    code_verifier: &str,
    hwid: &str,
) -> Result<StoredAuthSession, String> {
    let payload = serde_json::json!({
        "code": code.trim(),
        "codeVerifier": code_verifier,
        "hwid": hwid,
    });
    let body_bytes =
        serde_json::to_vec(&payload).map_err(|e| format!("序列化换取请求失败：{e}"))?;
    let url = format!("{api_origin}/api/auth/desktop/token");
    let res = api_request_json(
        &ApiHttpRequest {
            method: "POST",
            url: &url,
            bearer_token: None,
            hwid: Some(hwid),
            json_body: Some(&body_bytes),
        },
        api_origin,
    )?;

    let env: ApiEnvelope<TokenExchangeData> =
        serde_json::from_slice(&res.body).map_err(|e| format!("解析令牌响应失败：{e}"))?;
    if !(200..300).contains(&res.status) || !env.ok {
        let msg = env
            .error
            .and_then(|e| e.message)
            .unwrap_or_else(|| format!("换取令牌失败（HTTP {}）", res.status));
        return Err(msg);
    }
    let data = env.data.ok_or_else(|| "令牌响应内容为空".to_string())?;
    Ok(StoredAuthSession {
        access_token: data.access_token,
        expires_at: data.expires_at,
        hwid: data.device.hwid,
        device_id: data.device.id,
        user: data.user,
    })
}

fn wait_for_loopback_callback(
    listener: TcpListener,
    expected_state: &str,
    cancel: &AtomicBool,
) -> Result<(String, String), String> {
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消授权。".into());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let target = first_line.split_whitespace().nth(1).unwrap_or("");
                if target.starts_with("/favicon.ico") {
                    let _ =
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
                    continue;
                }
                if let Some((code, state)) = parse_callback_query(target) {
                    if state != expected_state {
                        let _ = stream.write_all(
                            http_html_response(
                                "400 Bad Request",
                                "授权状态校验失败",
                                "请返回 Glide-Dock 设置中心重试或使用手动授权码。",
                            )
                            .as_bytes(),
                        );
                        return Err("授权回调 state 校验失败。".into());
                    }
                    let _ = stream.write_all(
                        http_success_html_response(
                            "Glide-Dock 授权成功",
                            "桌面端已完成授权绑定，您可以安全关闭此浏览器标签页。",
                        )
                        .as_bytes(),
                    );
                    let _ = stream.flush();
                    return Ok((code, state));
                }
                let _ = stream.write_all(
                    http_html_response(
                        "400 Bad Request",
                        "无效的回调参数",
                        "缺少授权码，请复制官网页面的手动授权码粘贴到设置中心。",
                    )
                    .as_bytes(),
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(100));
            }
            Err(err) => {
                return Err(format!("本地回调接收失败：{err}"));
            }
        }
    }
    Err("等待浏览器授权超时，可在设置中心粘贴官网授权码完成登录。".into())
}

fn http_success_html_response(title: &str, desc: &str) -> String {
    let body = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"color-scheme\" content=\"light dark\"><title>{title}</title><style>body{{font-family:'Segoe UI',system-ui,sans-serif;display:grid;place-items:center;min-height:100vh;margin:0;padding:24px;text-align:center;background:#f8fafc;color:#0f172a}}@media(prefers-color-scheme:dark){{body{{background:#0b1120;color:#f1f5f9}}main{{background:#111827!important;border-color:#1e293b!important}}}}main{{max-width:420px;padding:36px 32px;background:#fff;border:1px solid #e2e8f0;border-radius:16px;box-shadow:0 8px 30px rgba(0,0,0,.06)}}.badge{{width:64px;height:64px;margin:0 auto 18px}}svg{{width:64px;height:64px;display:block}}.c{{stroke:#0067c0;stroke-width:3;fill:rgba(0,103,192,.1);stroke-dasharray:145;animation:dc .45s cubic-bezier(.16,1,.3,1) both}}.t{{stroke:#0067c0;stroke-width:3.5;stroke-linecap:round;stroke-linejoin:round;fill:none;stroke-dasharray:36;animation:dt .32s cubic-bezier(.16,1,.3,1) .24s both}}@keyframes dc{{from{{stroke-dashoffset:145;transform:scale(.88);transform-origin:center}}to{{stroke-dashoffset:0;transform:scale(1);transform-origin:center}}}}@keyframes dt{{from{{stroke-dashoffset:36}}to{{stroke-dashoffset:0}}}}h1{{font-size:20px;margin:0 0 8px}}p{{font-size:14px;opacity:.75;margin:0;line-height:1.6}}</style></head><body><main><div class=\"badge\"><svg viewBox=\"0 0 52 52\"><circle class=\"c\" cx=\"26\" cy=\"26\" r=\"23\"/><path class=\"t\" d=\"M15.5 26.8 L22.5 33.8 L36.5 19.2\"/></svg></div><h1>{title}</h1><p>{desc}</p></main></body></html>"
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn http_html_response(status: &str, title: &str, desc: &str) -> String {
    let body = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"color-scheme\" content=\"light dark\"><title>{title}</title><style>body{{font-family:'Segoe UI',system-ui,sans-serif;display:grid;place-items:center;min-height:100vh;margin:0;padding:24px;text-align:center}}main{{max-width:420px;padding:32px;border:1px solid #d4d4d8;border-radius:16px}}h1{{font-size:20px;margin:0 0 8px}}p{{font-size:14px;opacity:.75;margin:0}}</style></head><body><main><h1>{title}</h1><p>{desc}</p></main></body></html>"
    );
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn parse_callback_query(target: &str) -> Option<(String, String)> {
    let (_, query) = target.split_once('?')?;
    let mut code = None;
    let mut state = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        let val = percent_decode(v);
        if k == "code" && !val.is_empty() {
            code = Some(val);
        } else if k == "state" && !val.is_empty() {
            state = Some(val);
        }
    }
    match (code, state) {
        (Some(c), Some(s)) => Some((c, s)),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_loopback_callback_query_and_decodes_tokens() {
        let parsed = parse_callback_query("/callback?code=gdc_abc%2D123&state=st%5Fxyz")
            .expect("parsed query");
        assert_eq!(parsed.0, "gdc_abc-123");
        assert_eq!(parsed.1, "st_xyz");
        assert!(parse_callback_query("/callback?state=only").is_none());
    }
}
