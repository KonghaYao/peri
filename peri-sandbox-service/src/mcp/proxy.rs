//! Forward requests to a ready worker and hold its activity guard until the response ends.

use std::sync::Arc;

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde_json::Value;

use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::Manager;
use crate::mcp::backend::SandboxMcp;
use crate::mcp::headers::forward_headers;
use crate::mcp::subscription;
use crate::mcp::{
    ProxyError, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, MCP_PROTOCOL_VERSION, REQUEST_BODY_TIMEOUT,
};

#[derive(Debug, Clone)]
pub struct McpProxy {
    manager: Arc<Manager>,
}

impl McpProxy {
    #[must_use]
    pub fn new(manager: Arc<Manager>) -> Self {
        Self { manager }
    }

    pub(crate) async fn handle_ready(
        &self,
        logical_env_id: &str,
        request: Request,
        expected: Option<&str>,
    ) -> Response {
        let guard = self.manager.begin_request(logical_env_id);
        let Some(backend) = self.manager.mcp_backend_for(logical_env_id, expected) else {
            return crate::v1::Problem::not_ready().into_response();
        };

        forward(backend, request, guard, |_| Ok(())).await
    }
}

/// Share the worker transport, subscription semantics and stream bounds.
/// Only the caller owns admission policy and the request's lifetime guard.
pub(crate) async fn forward(
    backend: Arc<SandboxMcp>,
    request: Request,
    guard: impl Send + 'static,
    admit: impl FnOnce(&Value) -> Result<(), StatusCode> + Send,
) -> Response {
    let (parts, body) = request.into_parts();
    let declared = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|declared| declared > MAX_REQUEST_BYTES) {
        return proxy_error_response(ProxyError::RequestTooLarge);
    }
    let bytes = match read_body(body).await {
        Ok(bytes) => bytes,
        Err(error) => return proxy_error_response(error),
    };

    if !backend.is_available() {
        return SwarmError::new(
            ErrorCode::McpUnavailable,
            "sandbox MCP upstream is unavailable.",
        )
        .into_response();
    }

    if let Ok(payload) = serde_json::from_slice::<Value>(&bytes) {
        if let Err(status) = admit(&payload) {
            return status.into_response();
        }
        observe_payload(&backend, &payload);
        if let Some(listen) = subscription::parse_listen(&payload) {
            let response = subscription::open(&backend, listen).await;
            return finish(response, guard, backend);
        }
    }

    let inner = build_inner_request(
        parts.method,
        &parts.headers,
        backend.inner_token(),
        Some(bytes),
    );
    let mut response = backend.handle_http(inner).await;
    if response.status() == StatusCode::ACCEPTED {
        response.headers_mut().insert(
            "mcp-protocol-version",
            HeaderValue::from_static(MCP_PROTOCOL_VERSION),
        );
    }
    finish(response, guard, backend)
}

fn observe_payload(backend: &SandboxMcp, payload: &Value) {
    match payload {
        Value::Array(messages) => {
            for message in messages {
                backend.observe(message);
            }
        }
        message => backend.observe(message),
    }
}

async fn read_body(body: Body) -> Result<Bytes, ProxyError> {
    let read = to_bytes(body, MAX_REQUEST_BYTES);
    match tokio::time::timeout(REQUEST_BODY_TIMEOUT, read).await {
        Err(_) => Err(ProxyError::RequestTimeout),
        Ok(Err(error)) if error.to_string().to_lowercase().contains("length limit") => {
            Err(ProxyError::RequestTooLarge)
        }
        Ok(Err(_)) => Err(ProxyError::RequestUnreadable),
        Ok(Ok(bytes)) if bytes.len() > MAX_REQUEST_BYTES => Err(ProxyError::RequestTooLarge),
        Ok(Ok(bytes)) => Ok(bytes),
    }
}

fn proxy_error_response(error: ProxyError) -> Response {
    let body = serde_json::json!({ "error": error.message() }).to_string();
    (
        error.status(),
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

fn build_inner_request(
    method: Method,
    outer_headers: &axum::http::HeaderMap,
    inner_token: &str,
    body: Option<Bytes>,
) -> axum::http::Request<Body> {
    let headers = forward_headers(outer_headers, inner_token);
    let mut builder = axum::http::Request::builder()
        .method(method.clone())
        .uri("http://localhost/mcp");
    for (name, value) in &headers {
        builder = builder.header(name, value);
    }
    let body = if method == Method::GET || method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(body.unwrap_or_default())
    };
    builder.body(body).expect("inner MCP request is valid")
}

/// 把响应体接上 in-flight guard、33 MiB 上限与只读任务观察。
///
/// body 读完/断开才释放占用；任务观察只解析 SSE `data:` 中的 JSON-RPC 结果，
/// 不改写任何字节。
fn finish(response: Response, guard: impl Send + 'static, backend: Arc<SandboxMcp>) -> Response {
    let (parts, body) = response.into_parts();
    let stream = body.into_data_stream();
    let tap = ResponseTap {
        backend,
        buffer: String::new(),
    };
    let limited = futures::stream::unfold(
        (stream, guard, 0usize, tap),
        |(mut stream, guard, seen, mut tap)| async move {
            match stream.next().await {
                Some(Ok(chunk)) => {
                    tap.observe(&chunk);
                    let total = seen.saturating_add(chunk.len());
                    if total > MAX_RESPONSE_BYTES {
                        return Some((
                            Err(std::io::Error::other("MCP response exceeds 33 MiB")),
                            (stream, guard, total, tap),
                        ));
                    }
                    Some((Ok(chunk), (stream, guard, total, tap)))
                }
                Some(Err(error)) => Some((
                    Err(std::io::Error::other(error)),
                    (stream, guard, seen, tap),
                )),
                None => None,
            }
        },
    );
    Response::from_parts(parts, Body::from_stream(limited))
}

#[cfg(target_os = "linux")]
pub(crate) async fn handle_vault(
    backend: Arc<SandboxMcp>,
    request: Request,
    activity: impl Send + 'static,
) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = if parts.method == Method::POST {
        match read_body(body).await {
            Ok(bytes) => Some(bytes),
            Err(error) => return proxy_error_response(error),
        }
    } else {
        None
    };
    if let Some(payload) = bytes
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
    {
        observe_payload(&backend, &payload);
        if let Some(listen) = subscription::parse_listen(&payload) {
            let response = subscription::open(&backend, listen).await;
            return finish(response, activity, backend);
        }
    }
    let inner = build_inner_request(parts.method, &parts.headers, backend.inner_token(), bytes);
    let response = backend.handle_http(inner).await;
    finish(response, activity, backend)
}

/// 从转发给外层的 SSE 中读取任务结果/通知；只观察，不缓存业务输出。
struct ResponseTap {
    backend: Arc<SandboxMcp>,
    buffer: String,
}

impl ResponseTap {
    fn observe(&mut self, chunk: &[u8]) {
        self.buffer.push_str(&String::from_utf8_lossy(chunk));
        while let Some(index) = self.buffer.find("\n\n") {
            let event: String = self.buffer.drain(..index + 2).collect();
            for line in event.lines() {
                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                if let Ok(message) = serde_json::from_str::<Value>(data) {
                    self.backend.observe_outbound(&message);
                }
            }
        }
        // 防御异常超长无分隔符输出；任务元数据很小，丢弃不影响 busy 判定。
        if self.buffer.len() > 1024 * 1024 {
            self.buffer.clear();
        }
    }
}

#[cfg(test)]
#[path = "proxy_body_test.rs"]
mod body_tests;
