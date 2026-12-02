//! `subscriptions/listen` 的外层 relay。
//!
//! 与 Bun `server/http.ts` 的 `serveListen` 同形：直接把 worker 的 rmcp
//! `subscriptions/listen` 句柄接到外层 SSE，不经过内层 Streamable HTTP 的通用
//! 通知白名单。行为：
//! - ACK `notifications/subscriptions/acknowledged` 携带 honoredFilter 与
//!   `io.modelcontextprotocol/subscriptionId`；
//! - ACK 由上游返回前由 rmcp 客户端缓冲（容量 64）；溢出映射
//!   200 + JSON-RPC `-32603`；
//! - 空闲每 10s 写 `: keepalive`；
//! - 上游正常结束写 `{resultType:"complete"}`；
//! - 单条通知序列化后 > 1 MiB 立即关闭订阅；
//! - 客户端断开由响应体 Drop 取消上游订阅。

use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{header, StatusCode};
use axum::response::Response;
use rmcp::model::SubscriptionFilter;
use rmcp::service::{ServiceError, SubscriptionEnd};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::mcp::backend::SandboxMcp;
use crate::mcp::{KEEPALIVE_INTERVAL, MAX_LISTEN_NOTIFICATION_BYTES, MAX_PRE_ACK_NOTIFICATIONS};

/// `_meta` 中的订阅关联键。
pub const SUBSCRIPTION_ID_KEY: &str = "io.modelcontextprotocol/subscriptionId";
const PROTOCOL_VERSION_META_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES_META_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const JSON_CONTENT_TYPE: &str = "application/json";
const EVENT_STREAM_CONTENT_TYPE: &str = "text/event-stream";

/// 一条可 relay 的 `subscriptions/listen`。
#[derive(Debug, Clone)]
pub struct ListenRequest {
    /// 外层请求 id（字符串或数字）。
    pub id: Value,
    /// 请求的订阅过滤。
    pub filter: SubscriptionFilter,
}

/// 只接受 Bun `listenRequest` 同形的现代请求；其余交给内层协议校验。
#[must_use]
pub fn parse_listen(message: &Value) -> Option<ListenRequest> {
    if message.get("method").and_then(Value::as_str) != Some("subscriptions/listen") {
        return None;
    }
    let id = message.get("id")?;
    if !id.is_string() && !id.is_number() {
        return None;
    }
    let params = message.get("params")?.as_object()?;
    let notifications = params.get("notifications")?.as_object()?;
    let meta = params.get("_meta")?.as_object()?;
    if !meta.get(PROTOCOL_VERSION_META_KEY)?.is_string() {
        return None;
    }
    if !meta.get(CLIENT_CAPABILITIES_META_KEY)?.is_object() {
        return None;
    }
    let filter = serde_json::from_value(Value::Object(notifications.clone())).ok()?;
    Some(ListenRequest {
        id: id.clone(),
        filter,
    })
}

/// 对 worker peer 建立订阅并返回 SSE 响应。
pub async fn open(mcp: &SandboxMcp, request: ListenRequest) -> Response {
    let peer = mcp.peer().clone();
    let subscription = match peer.listen(request.filter).await {
        Ok(subscription) => subscription,
        Err(ServiceError::SubscriptionLagged { capacity }) => {
            return overflow_response(&request.id, capacity);
        }
        Err(error) => return relay_error_response(&request.id, &error.to_string()),
    };
    let acknowledged = serde_json::to_value(subscription.acknowledged())
        .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
    let (sender, receiver) = mpsc::channel(MAX_PRE_ACK_NOTIFICATIONS);
    let cancel = CancellationToken::new();
    let relay_cancel = cancel.clone();
    let outer_id = request.id.clone();
    tokio::spawn(async move {
        relay(subscription, outer_id, acknowledged, sender, relay_cancel).await;
    });
    sse_response(receiver, cancel)
}

fn sse_response(
    receiver: mpsc::Receiver<Result<Bytes, std::io::Error>>,
    cancel: CancellationToken,
) -> Response {
    let stream = futures::stream::unfold(
        (receiver, CancelGuard(cancel)),
        |(mut receiver, guard)| async move {
            receiver.recv().await.map(|item| (item, (receiver, guard)))
        },
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, EVENT_STREAM_CONTENT_TYPE)
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .body(Body::from_stream(stream))
        .expect("SSE response is valid")
}

struct CancelGuard(CancellationToken);

impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn relay(
    mut subscription: rmcp::service::Subscription,
    outer_id: Value,
    acknowledged: Value,
    sender: mpsc::Sender<Result<Bytes, std::io::Error>>,
    cancel: CancellationToken,
) {
    let ack = json!({
        "jsonrpc": "2.0",
        "method": "notifications/subscriptions/acknowledged",
        "params": {
            "notifications": acknowledged,
            "_meta": { SUBSCRIPTION_ID_KEY: outer_id.clone() },
        },
    });
    if send_event(&sender, &ack).await.is_err() {
        let _ = subscription.cancel().await;
        return;
    }
    let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    keepalive.tick().await;
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = subscription.cancel().await;
                return;
            }
            _ = keepalive.tick() => {
                if sender
                    .send(Ok(Bytes::from_static(b": keepalive\n\n")))
                    .await
                    .is_err()
                {
                    let _ = subscription.cancel().await;
                    return;
                }
            }
            next = subscription.next() => {
                match next {
                    Ok(Some(notification)) => {
                        let payload = notification_payload(notification, &outer_id);
                        let Some(chunk) = notification_chunk(&payload) else {
                            tracing::warn!(
                                limit = MAX_LISTEN_NOTIFICATION_BYTES,
                                "sandbox listen notification exceeds 1 MiB; closing subscription"
                            );
                            let _ = subscription.cancel().await;
                            return;
                        };
                        if sender.send(Ok(chunk)).await.is_err() {
                            let _ = subscription.cancel().await;
                            return;
                        }
                    }
                    Ok(None) => {
                        if matches!(subscription.end(), Some(SubscriptionEnd::Graceful(_))) {
                            let _ = send_event(&sender, &complete_payload(&outer_id)).await;
                        }
                        return;
                    }
                    Err(_) => {
                        let _ = subscription.cancel().await;
                        return;
                    }
                }
            }
        }
    }
}

async fn send_event(
    sender: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    payload: &Value,
) -> Result<(), ()> {
    let Some(chunk) = notification_chunk(payload) else {
        return Err(());
    };
    sender.send(Ok(chunk)).await.map_err(|_| ())
}

/// 序列化一条 `event: message`；> 1 MiB 返回 `None`（调用方关闭订阅）。
fn notification_chunk(payload: &Value) -> Option<Bytes> {
    let text = payload.to_string();
    (text.len() <= MAX_LISTEN_NOTIFICATION_BYTES)
        .then(|| Bytes::from(format!("event: message\ndata: {text}\n\n")))
}

/// 正常结束帧。
fn complete_payload(outer_id: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": outer_id,
        "result": {
            "resultType": "complete",
            "_meta": { SUBSCRIPTION_ID_KEY: outer_id },
        },
    })
}

fn notification_payload(notification: rmcp::model::ServerNotification, outer_id: &Value) -> Value {
    let mut payload = serde_json::to_value(notification).unwrap_or(Value::Null);
    let Some(object) = payload.as_object_mut() else {
        return payload;
    };
    let params = object
        .entry("params")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !params.is_object() {
        *params = Value::Object(serde_json::Map::new());
    }
    if let Some(params) = params.as_object_mut() {
        let meta = params
            .entry("_meta")
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if !meta.is_object() {
            *meta = Value::Object(serde_json::Map::new());
        }
        if let Some(meta) = meta.as_object_mut() {
            meta.insert(SUBSCRIPTION_ID_KEY.to_owned(), outer_id.clone());
        }
    }
    payload
}

fn overflow_response(id: &Value, capacity: usize) -> Response {
    tracing::warn!(
        capacity,
        "sandbox subscriptions/listen pre-ack queue overflow"
    );
    relay_error_response(id, "listen notification queue overflow")
}

fn relay_error_response(id: &Value, message: &str) -> Response {
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": -32603, "message": message },
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, JSON_CONTENT_TYPE)
        .body(Body::from(body.to_string()))
        .expect("JSON-RPC error response is valid")
}

/// keepalive 周期；测试用来固定协议常量。
#[must_use]
pub fn keepalive_interval() -> Duration {
    KEEPALIVE_INTERVAL
}

#[cfg(test)]
#[path = "subscription_test.rs"]
mod tests;
