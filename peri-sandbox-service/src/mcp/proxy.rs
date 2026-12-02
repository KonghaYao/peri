//! `/sandboxes/{id}/mcp` 外层代理：状态码、冷态、占用与转发。
//!
//! 顺序照 Bun `swarm/server.ts::proxyMcp/routeMcp`：
//! 1. 先 `begin_request`（在途 pin），再等已开始的 close 结算；
//! 2. 运行中直接转发；无预留/已 stopped 404；冷态非 POST 405 `sandbox_cold`；
//! 3. 冷态 POST 先尝试快照；其余读 body 后 `ensure_for_request` 复检；
//! 4. 响应体 Drop guard 在读完/断开/取消后才释放 in-flight。

use std::sync::Arc;

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde_json::Value;

use crate::admin::JSON_CONTENT_TYPE;
use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::{Manager, SandboxState};
use crate::mcp::backend::SandboxMcp;
use crate::mcp::cold::{ColdAnswer, ColdSnapshot};
use crate::mcp::headers::forward_headers;
use crate::mcp::subscription;
use crate::mcp::{
    ProxyError, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, MCP_PROTOCOL_VERSION, REQUEST_BODY_TIMEOUT,
};

/// 外层代理状态：manager + 启动时缓存的冷态快照。
#[derive(Clone)]
pub struct McpProxy {
    manager: Arc<Manager>,
    cold: Arc<ColdSnapshot>,
}

impl std::fmt::Debug for McpProxy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpProxy")
            .field("manager", &self.manager)
            .field("cold", &self.cold)
            .finish()
    }
}

impl McpProxy {
    /// 构造代理。
    #[must_use]
    pub fn new(manager: Arc<Manager>, cold: Arc<ColdSnapshot>) -> Self {
        Self { manager, cold }
    }

    /// 处理一条已通过方法/路径校验的 MCP 请求。
    pub async fn handle(&self, logical_env_id: &str, request: Request) -> Response {
        self.forward(logical_env_id, request, true, None).await
    }

    pub(crate) async fn handle_ready(
        &self,
        logical_env_id: &str,
        request: Request,
        expected: Option<&str>,
    ) -> Response {
        self.forward(logical_env_id, request, false, expected).await
    }

    async fn forward(
        &self,
        logical_env_id: &str,
        request: Request,
        allow_cold: bool,
        expected: Option<&str>,
    ) -> Response {
        let guard = self.manager.begin_request(logical_env_id);
        // 先等在途 close 结算：reclaim first wins。
        if allow_cold {
            self.manager.when_close_settled(logical_env_id).await;
        }

        let (parts, body) = request.into_parts();
        let method = parts.method.clone();
        let mut backend = self.manager.mcp_backend_for(logical_env_id, expected);

        if backend.is_none() {
            if !allow_cold {
                return crate::v1::Problem::not_ready().into_response();
            }
            if !self.manager.can_start(logical_env_id).await {
                return SwarmError::new(ErrorCode::SandboxNotFound, "sandbox is not running.")
                    .into_response();
            }
            if method != Method::POST {
                let mut response = SwarmError::new(
                    ErrorCode::SandboxCold,
                    "sandbox is reserved; the first tools/call starts it.",
                )
                .into_response();
                response
                    .headers_mut()
                    .insert(header::ALLOW, HeaderValue::from_static("POST"));
                return response;
            }
        }

        // 外层 body 上限与慢 body 超时；Bun inner 先读完整 body 再分派。
        let mut payload = None;
        let body_bytes = if method == Method::POST {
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
            payload = serde_json::from_slice::<Value>(&bytes).ok();
            Some(bytes)
        } else {
            None
        };

        if backend.is_none() {
            let cold_answer = payload.as_ref().and_then(|value| self.cold.answer(value));
            match cold_answer {
                Some(ColdAnswer::Json(value)) => return cold_json_response(&value),
                Some(ColdAnswer::Accepted) => return cold_accepted_response(),
                None => {}
            }
            let description = match self.manager.ensure_for_request(logical_env_id).await {
                Ok(Some(description)) => description,
                Ok(None) => {
                    return SwarmError::new(ErrorCode::SandboxNotFound, "sandbox is not running.")
                        .into_response();
                }
                Err(error) => return error.into_response(),
            };
            if description.state != SandboxState::Ready {
                return SwarmError::new(
                    ErrorCode::SandboxNotReady,
                    format!("sandbox is {}.", state_label(description.state)),
                )
                .into_response();
            }
            backend = self.manager.mcp_backend(logical_env_id);
        }

        let Some(backend) = backend else {
            return SwarmError::new(
                ErrorCode::McpUnavailable,
                "sandbox MCP endpoint is unavailable.",
            )
            .into_response();
        };
        if !backend.is_available() {
            return SwarmError::new(
                ErrorCode::McpUnavailable,
                "sandbox MCP upstream is unavailable.",
            )
            .into_response();
        }

        if let Some(payload) = &payload {
            observe_payload(&backend, payload);
            if let Some(listen) = subscription::parse_listen(payload) {
                let response = subscription::open(&backend, listen).await;
                return finish(response, guard, backend);
            }
        }

        let inner = build_inner_request(method, &parts.headers, backend.inner_token(), body_bytes);
        let mut response = backend.handle_http(inner).await;
        if response.status() == StatusCode::ACCEPTED {
            response.headers_mut().insert(
                "mcp-protocol-version",
                HeaderValue::from_static(MCP_PROTOCOL_VERSION),
            );
        }
        finish(response, guard, backend)
    }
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

fn cold_json_response(value: &Value) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, JSON_CONTENT_TYPE)
        .header("mcp-protocol-version", MCP_PROTOCOL_VERSION)
        .body(Body::from(value.to_string()))
        .expect("cold JSON response is valid")
}

fn cold_accepted_response() -> Response {
    Response::builder()
        .status(StatusCode::ACCEPTED)
        .header("mcp-protocol-version", MCP_PROTOCOL_VERSION)
        .body(Body::empty())
        .expect("cold accepted response is valid")
}

fn state_label(state: SandboxState) -> &'static str {
    match state {
        SandboxState::Reserved => "reserved",
        SandboxState::Starting => "starting",
        SandboxState::Ready => "ready",
        SandboxState::Stopped => "stopped",
        SandboxState::Failed => "failed",
    }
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
