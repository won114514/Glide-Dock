//! Runtime & compile-time resolution for the official Glide-Dock homepage API origin.

const DEFAULT_PRODUCTION_API_ORIGIN: &str = "https://dock.xiaowon.cn";

/// Resolves the active API base origin (no trailing slash).
///
/// Priority: runtime env `GLIDE_API_BASE_URL` -> compile-time env `GLIDE_API_BASE_URL`
/// -> `https://dock.xiaowon.cn`.
#[must_use]
pub(super) fn resolve_api_origin() -> String {
    if let Ok(runtime_url) = std::env::var("GLIDE_API_BASE_URL") {
        let trimmed = runtime_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(compile_url) = option_env!("GLIDE_API_BASE_URL") {
        let trimmed = compile_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_PRODUCTION_API_ORIGIN.to_string()
}
