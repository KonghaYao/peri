//! Registry 基址规范化（设计 §3.1）。

use thiserror::Error;
use url::Url;

/// 基址规范化失败。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RegistryUrlError {
    #[error("invalid registry URL: {0}")]
    Parse(String),
    #[error("registry URL must use http or https")]
    UnsupportedScheme,
    #[error("registry URL must not contain userinfo")]
    UserinfoForbidden,
    #[error("registry URL must not contain a query string")]
    QueryForbidden,
    #[error("registry URL must not contain a fragment")]
    FragmentForbidden,
    #[error("registry base URL must not include API version segment /v0.1")]
    ApiVersionInBase,
}

/// 规范化 Registry 基址：保留部署子路径，去掉末尾斜线，去掉默认端口；
/// 拒绝 userinfo / query / fragment，以及基址中的重复 `/v0.1` 版本前缀。
pub fn normalize_registry_base_url(raw: &str) -> Result<String, RegistryUrlError> {
    let trimmed = raw.trim();
    let mut parsed = Url::parse(trimmed).map_err(|e| RegistryUrlError::Parse(e.to_string()))?;

    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err(RegistryUrlError::UnsupportedScheme),
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RegistryUrlError::UserinfoForbidden);
    }
    if parsed.query().is_some() {
        return Err(RegistryUrlError::QueryForbidden);
    }
    if parsed.fragment().is_some() {
        return Err(RegistryUrlError::FragmentForbidden);
    }

    // 去掉默认端口（Url 序列化会省略默认端口；显式 set_port(None) 清掉等价端口）。
    if parsed.port().is_some() {
        let default = match parsed.scheme() {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        };
        if parsed.port() == default {
            let _ = parsed.set_port(None);
        }
    }

    let mut path = parsed.path().to_string();
    while path.ends_with('/') && path.len() > 1 {
        path.pop();
    }
    if path == "/" {
        path.clear();
    }

    // 基址独立于 API 版本；拒绝已带 /v0.1 的重复前缀。
    let path_lower = path.to_ascii_lowercase();
    if path_lower == "/v0.1"
        || path_lower.ends_with("/v0.1")
        || path_lower.contains("/v0.1/")
    {
        return Err(RegistryUrlError::ApiVersionInBase);
    }

    parsed.set_path(&path);
    // Url::set_path("") 对无路径主机可能留下 "/"；统一输出无尾斜线。
    let mut out = parsed.to_string();
    if out.ends_with('/') {
        out.pop();
    }
    Ok(out)
}
