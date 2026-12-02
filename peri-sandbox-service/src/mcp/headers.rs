//! 外层请求头过滤与内层凭据替换。
//!
//! 与 Bun `swarm/forward.ts` 的 `STRIPPED_REQUEST_HEADERS` 对齐：hop-by-hop、
//! 外层凭据与浏览器作用域头都不能进入内层；`mcp-*` 头（含 `mcp-session-id`、
//! `mcp-protocol-version`）必须原样透传。内层服务在进程内运行，但仍插入每实例
//! Bearer 并补一个合法的 `Host`，让转发路径与真实内层端点保持同一形状。

use axum::http::{header, HeaderMap, HeaderValue};

/// 内层服务需要的 `Host`；只存在于进程内请求，不是外层客户端头。
const INNER_HOST: &str = "localhost";

/// 固定剥离的头（小写）。
const STRIPPED: &[&str] = &[
    "authorization",
    "connection",
    "content-length",
    "cookie",
    "host",
    "keep-alive",
    "origin",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "x-peri-sandbox-token",
    "x-peri-swarm-token",
    "x-rivet-token",
];

/// 是否剥离：固定表 + `proxy-*` + `x-peri-*-token`。
#[must_use]
pub fn is_stripped(name: &str) -> bool {
    STRIPPED.contains(&name)
        || name.starts_with("proxy-")
        || (name.starts_with("x-peri-") && name.ends_with("-token"))
}

/// 过滤外层头并插入内层 Bearer / Host。
///
/// 返回的头表只用于进程内请求；调用方负责再设置 method/uri/body。
/// `mcp-*` 头不增删：客户端发什么就透传什么（含 `mcp-session-id`）。
#[must_use]
pub fn forward_headers(outer: &HeaderMap, inner_token: &str) -> HeaderMap {
    let mut headers = HeaderMap::with_capacity(outer.len() + 2);
    for (name, value) in outer {
        if is_stripped(name.as_str()) {
            continue;
        }
        headers.append(name.clone(), value.clone());
    }
    // 每实例内层凭据替换外层 Authorization。
    let bearer = format!("Bearer {inner_token}");
    if let Ok(value) = HeaderValue::from_str(&bearer) {
        headers.insert(header::AUTHORIZATION, value);
    }
    headers.insert(header::HOST, HeaderValue::from_static(INNER_HOST));
    headers
}

#[cfg(test)]
#[path = "headers_test.rs"]
mod tests;
