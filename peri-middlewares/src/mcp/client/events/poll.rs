//! poll 投递循环：节奏、缺口、cursor 持久化与有界重试。
//!
//! 规范要点（SEP-3415 §Poll-Based Delivery / §Cursor Lifecycle）：
//! - `hasMore: true` ⇒ 立即用新 cursor 续拉（忽略 `nextPollMs`），但客户端仍要按
//!   自己的 floor 保护，避免被诱导成紧循环；
//! - `nextPollMs` 只是建议，客户端可以更慢；
//! - 响应 `cursor: null` ⇒ 该类型不支持 replay，不得持久化、后续也不再带 cursor；
//! - `truncated: true` 是唯一缺口信号（绝不是 JSON-RPC error），持久化新 cursor、
//!   发缺口诊断，**不**重连 / 重订阅。

use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::session::MessageKind;
use rmcp::model::{ClientRequest, CustomRequest};
use rmcp::service::{Peer, PeerRequestOptions, RoleClient};
use serde_json::{json, Map, Value};

use super::delivery::{truncated_reminder, DeliveryLabel};
use super::protocol::{
    classify_service_error, parse_poll_result, FailureClass, PollPage, EVENTS_POLL_METHOD,
};
use super::state::EventStateKey;
use super::{current_peer, retry_delay, EVENT_REQUEST_TIMEOUT, MAX_RETRIES};
use crate::mcp::client::McpClientPool;

/// 默认 `maxAgeMs`（规范示例值）：落后时最多回放 5 分钟。
pub(crate) const DEFAULT_MAX_AGE_MS: u64 = 300_000;
/// 默认单批事件上限。
pub(crate) const DEFAULT_MAX_EVENTS: u32 = 20;
/// 默认轮询下限（规范建议的可配置 floor 默认 1000 ms）。
pub(crate) const DEFAULT_POLL_FLOOR_MS: u64 = 1_000;
/// 客户端自设的轮询上限：再慢也不超过 5 分钟一次。
pub(crate) const MAX_POLL_INTERVAL: Duration = Duration::from_secs(300);

/// 一条 poll 订阅的循环参数（已通过配置校验与发现期核对）。
#[derive(Debug, Clone)]
pub(crate) struct PollLoop {
    pub(crate) server: String,
    pub(crate) event: String,
    pub(crate) arguments: Value,
    pub(crate) max_events: u32,
    pub(crate) min_poll_interval_ms: u64,
    pub(crate) max_age_ms: Option<u64>,
    pub(crate) kind: MessageKind,
    pub(crate) state_key: EventStateKey,
}

/// 一次 poll 请求的 params（`cursor` 缺失 ≡ `null`）。
pub(crate) fn poll_params(loop_config: &PollLoop, cursor: Option<&str>) -> Value {
    let mut params = Map::new();
    params.insert("name".into(), json!(loop_config.event));
    params.insert("arguments".into(), loop_config.arguments.clone());
    if let Some(cursor) = cursor {
        params.insert("cursor".into(), json!(cursor));
    }
    if let Some(max_age_ms) = loop_config.max_age_ms {
        params.insert("maxAgeMs".into(), json!(max_age_ms));
    }
    params.insert("maxEvents".into(), json!(loop_config.max_events));
    Value::Object(params)
}

/// 下一次 poll 的等待时长。
///
/// `hasMore` ⇒ floor（立即续拉的安全版）；否则 `clamp(nextPollMs, floor, 300s)`。
pub(crate) fn poll_delay(has_more: bool, next_poll_ms: Option<u64>, floor_ms: u64) -> Duration {
    if has_more {
        return Duration::from_millis(floor_ms);
    }
    let suggested = Duration::from_millis(next_poll_ms.unwrap_or(floor_ms));
    suggested
        .max(Duration::from_millis(floor_ms))
        .min(MAX_POLL_INTERVAL)
}

/// 循环体：直到任务被生命周期停止点 abort，或出现终态错误 / 重试耗尽。
pub(crate) async fn run(
    pool: Arc<McpClientPool>,
    loop_config: PollLoop,
    initial_peer: Peer<RoleClient>,
) {
    let mut state = pool
        .events_state
        .load(&loop_config.state_key)
        .unwrap_or_default();
    let mut retries = 0usize;
    loop {
        // 重连换代后以池里的当前 peer 为准；池尚未登记（初次装配）时用本次连接的克隆。
        let peer = current_peer(&pool, &loop_config.server).unwrap_or_else(|| initial_peer.clone());
        let params = poll_params(&loop_config, state.cursor.as_deref());
        match poll_once(&peer, params).await {
            Ok(page) => {
                retries = 0;
                let delivered = pool
                    .deliver_event_occurrences(
                        &loop_config.server,
                        &loop_config.event,
                        DeliveryLabel::Poll,
                        loop_config.kind,
                        &mut state,
                        page.events,
                    )
                    .await;
                // 先投递、后推进并持久化：崩溃点落在中间只会重发（at-least-once）。
                state.cursor = page.cursor.clone();
                pool.events_state.save(&loop_config.state_key, &state);
                tracing::debug!(
                    server = %loop_config.server,
                    event = %loop_config.event,
                    delivered,
                    has_more = page.has_more,
                    truncated = page.truncated,
                    has_cursor = state.cursor.is_some(),
                    "MCP events poll 批次完成"
                );
                if page.truncated {
                    let reminder = truncated_reminder(
                        &loop_config.server,
                        &loop_config.event,
                        DeliveryLabel::Poll,
                    );
                    pool.broadcast_event_reminder(
                        &loop_config.server,
                        "truncated",
                        MessageKind::Info,
                        reminder,
                    )
                    .await;
                }
                let delay = poll_delay(
                    page.has_more,
                    page.next_poll_ms,
                    loop_config.min_poll_interval_ms,
                );
                peri_time::sleep(delay).await;
            }
            Err(FailureClass::Terminal(reason)) => {
                tracing::warn!(
                    server = %loop_config.server,
                    event = %loop_config.event,
                    reason,
                    "MCP 事件订阅终止（不可重试）"
                );
                let reminder = super::delivery::skipped_reminder(
                    &loop_config.server,
                    Some(&loop_config.event),
                    "mcp_events_skipped",
                    reason,
                );
                pool.broadcast_event_reminder(
                    &loop_config.server,
                    "skip",
                    MessageKind::Info,
                    reminder,
                )
                .await;
                return;
            }
            Err(FailureClass::Retry) => {
                retries += 1;
                if retries > MAX_RETRIES {
                    tracing::warn!(
                        server = %loop_config.server,
                        event = %loop_config.event,
                        attempts = retries - 1,
                        "MCP 事件 poll 重试耗尽，退出"
                    );
                    let reminder = super::delivery::skipped_reminder(
                        &loop_config.server,
                        Some(&loop_config.event),
                        "mcp_events_skipped",
                        "retry_exhausted",
                    );
                    pool.broadcast_event_reminder(
                        &loop_config.server,
                        "skip",
                        MessageKind::Info,
                        reminder,
                    )
                    .await;
                    return;
                }
                let delay = retry_delay(retries);
                tracing::debug!(
                    server = %loop_config.server,
                    event = %loop_config.event,
                    attempt = retries,
                    delay_ms = delay.as_millis() as u64,
                    "MCP 事件 poll 失败，退避后重试"
                );
                peri_time::sleep(delay).await;
            }
        }
    }
}

async fn poll_once(peer: &Peer<RoleClient>, params: Value) -> Result<PollPage, FailureClass> {
    let request =
        ClientRequest::CustomRequest(CustomRequest::new(EVENTS_POLL_METHOD, Some(params)));
    let handle = match peer
        .send_request_with_option(
            request,
            PeerRequestOptions::with_timeout(EVENT_REQUEST_TIMEOUT),
        )
        .await
    {
        Ok(handle) => handle,
        Err(error) => return Err(classify_service_error(&error)),
    };
    match handle.await_response().await {
        Ok(result) => match super::custom_result_payload(result) {
            Some(payload) => parse_poll_result(&payload).map_err(|error| {
                tracing::debug!(reason = error.reason, "MCP events/poll 响应形状不符");
                FailureClass::Terminal(error.reason)
            }),
            None => Err(FailureClass::Terminal("unexpected_result")),
        },
        Err(error) => Err(classify_service_error(&error)),
    }
}
