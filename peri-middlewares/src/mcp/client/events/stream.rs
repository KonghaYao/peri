//! push（`events/stream`）投递循环：长请求 + 通知路由 + 死流重连。
//!
//! 规范要点（SEP-3415 §Push-Based Delivery / §Lifecycle）：
//! - `events/stream` 是长生命周期请求：先用 `notifications/events/active` 确认
//!   （携带授予的 `heartbeatMs` 与 `truncated`），随后 `event` / `heartbeat` /
//!   `error` / `terminated` 通知到达；
//! - 每条通知的关联键是 `params._meta["io.modelcontextprotocol/subscriptionId"]`；
//! - 自 `active` 起 3 × `heartbeatMs` 无任何消息 ⇒ 视为死流，用最后 cursor 重连；
//! - `error` 只表示单条事件失败（流保持），`terminated` 才结束订阅；
//! - 客户端不得把默认请求超时套在 `events/stream` 上（心跳才是活性信号）；
//! - stdio 取消必须显式发 `notifications/cancelled`（drop 不会发）。

use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::session::MessageKind;
use rmcp::model::{ClientRequest, CustomRequest};
use rmcp::service::{Peer, PeerRequestOptions, RoleClient};
use serde_json::{json, Map, Value};

use super::delivery::{
    stream_overflow_reminder, terminated_reminder, truncated_reminder, DeliveryLabel,
};
use super::protocol::{StreamFrame, EVENTS_STREAM_METHOD};
use super::router::StreamRoute;
use super::state::{EventCursorState, EventStateKey};
use super::{current_peer, jitter_ms, retry_delay, MAX_RETRIES};
use crate::mcp::client::McpClientPool;

/// 规范推荐的心跳默认值（server 未在 `active` 授予时使用）。
pub(crate) const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(30);
/// 客户端建议的心跳间隔（server 可以收缩 / 放宽，授予值优先）。
pub(crate) const SUGGESTED_HEARTBEAT_MS: u64 = 15_000;
/// 授予心跳的上限：只用于避免 `Instant + 3 × 心跳` 溢出；真实 server 不会授予
/// 超过一天的心跳。上界先于死流阈值计算执行（见 `docs/reference/mcp-ecosystem.md` §5.6）。
const MAX_GRANTED_HEARTBEAT: Duration = Duration::from_secs(86_400);
/// 死流判定：3 × 授予心跳。
const DEAD_STREAM_HEARTBEATS: u32 = 3;

/// 一条 push 订阅的循环参数。
#[derive(Debug, Clone)]
pub(crate) struct StreamLoop {
    pub(crate) server: String,
    pub(crate) event: String,
    pub(crate) arguments: Value,
    pub(crate) max_age_ms: Option<u64>,
    pub(crate) kind: MessageKind,
    pub(crate) state_key: EventStateKey,
}

/// `events/stream` 的 params（`cursor` 缺失 ≡ `null`）。
pub(crate) fn stream_params(loop_config: &StreamLoop, cursor: Option<&str>) -> Value {
    let mut params = Map::new();
    params.insert("name".into(), json!(loop_config.event));
    params.insert("arguments".into(), loop_config.arguments.clone());
    if let Some(cursor) = cursor {
        params.insert("cursor".into(), json!(cursor));
    }
    if let Some(max_age_ms) = loop_config.max_age_ms {
        params.insert("maxAgeMs".into(), json!(max_age_ms));
    }
    params.insert("heartbeatMs".into(), json!(SUGGESTED_HEARTBEAT_MS));
    Value::Object(params)
}

/// 死流阈值：授予心跳 × 3（饱和乘法，避免病态授予值溢出）。
pub(crate) fn dead_stream_timeout(heartbeat: Duration) -> Duration {
    heartbeat.saturating_mul(DEAD_STREAM_HEARTBEATS)
}

/// `active` 授予的心跳 → 活性间隔：下限 1s，上限只防止时间运算溢出。
pub(crate) fn granted_heartbeat(granted_ms: u64) -> Duration {
    Duration::from_millis(granted_ms.max(1_000)).min(MAX_GRANTED_HEARTBEAT)
}

/// 一次 `events/stream` 会话的结束方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionOutcome {
    /// 收到最终 `StreamEventsResult`：优雅结束，不再重连。
    Finished,
    /// 路由被清空（生命周期停止 / 连接关闭）：直接退出。
    Stopped,
    /// 断流 / 死流：带 jitter 退避重连。
    Dead,
    /// 收到 `notifications/events/terminated`：订阅结束，不重连。
    Terminated,
}

pub(crate) async fn run(
    pool: Arc<McpClientPool>,
    loop_config: StreamLoop,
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
        let params = stream_params(&loop_config, state.cursor.as_deref());
        let request =
            ClientRequest::CustomRequest(CustomRequest::new(EVENTS_STREAM_METHOD, Some(params)));
        // 不给长请求加超时：心跳是唯一的活性信号（规范明确要求）。
        let mut handle = match peer
            .send_request_with_option(request, PeerRequestOptions::no_options())
            .await
        {
            Ok(handle) => handle,
            Err(error) => {
                tracing::warn!(
                    server = %loop_config.server,
                    event = %loop_config.event,
                    error = %error,
                    "MCP events/stream 打开失败"
                );
                if !backoff(&loop_config, &mut retries).await {
                    exhausted(&pool, &loop_config).await;
                    return;
                }
                continue;
            }
        };
        let subscription_id = handle.id.clone();
        let mut route = pool
            .events_router
            .register(&loop_config.server, &subscription_id);
        let (outcome, frames_received) =
            session(&pool, &loop_config, &mut state, &mut route, &mut handle).await;
        pool.events_router
            .unregister(&loop_config.server, &subscription_id);
        // 会话结束后再查一次：最后一次溢出可能没有后续帧可消费。
        // 生命周期停止不需要再发缺口诊断（订阅已被主动收口）。
        if outcome != SessionOutcome::Stopped {
            report_stream_overflow(&pool, &loop_config, &route).await;
        }
        // 规范：连续重试指「无任何消息」的连续次数。本次会话收到过任意帧 ⇒ 重置计数，
        // 长期订阅不会因为跨天的偶发断流累积到上限。
        if frames_received {
            retries = 0;
        }
        match outcome {
            SessionOutcome::Finished => {
                tracing::info!(
                    server = %loop_config.server,
                    event = %loop_config.event,
                    "MCP events/stream 优雅结束"
                );
                return;
            }
            SessionOutcome::Stopped => {
                // 生命周期停止点已清空路由：显式取消，让 server 释放订阅资源。
                let _ = handle
                    .cancel(Some("events subscription stopped".to_string()))
                    .await;
                return;
            }
            SessionOutcome::Terminated => {
                let _ = handle
                    .cancel(Some("events subscription terminated".to_string()))
                    .await;
                return;
            }
            SessionOutcome::Dead => {
                let _ = handle.cancel(Some("events stream lost".to_string())).await;
                if !backoff(&loop_config, &mut retries).await {
                    exhausted(&pool, &loop_config).await;
                    return;
                }
            }
        }
    }
}

/// 连续重连耗尽：与 poll 一致给出一条固定原因码的诊断。
async fn exhausted(pool: &Arc<McpClientPool>, loop_config: &StreamLoop) {
    let reminder = super::delivery::skipped_reminder(
        &loop_config.server,
        Some(&loop_config.event),
        "mcp_events_skipped",
        "retry_exhausted",
    );
    pool.broadcast_event_reminder(&loop_config.server, "skip", MessageKind::Info, reminder)
        .await;
}

/// 一次长请求会话（`active` → 事件 → 结束）；退出前不消费 `handle`。
///
/// 第二个返回值表示本次会话是否收到过任意 `notifications/events/*` 帧：
/// 重连退避只有在「连续无消息」时才累积（规范 §Lifecycle）。
async fn session(
    pool: &Arc<McpClientPool>,
    loop_config: &StreamLoop,
    state: &mut EventCursorState,
    route: &mut StreamRoute,
    handle: &mut rmcp::service::RequestHandle<RoleClient>,
) -> (SessionOutcome, bool) {
    let mut heartbeat = DEFAULT_HEARTBEAT;
    let mut last_message = peri_time::Instant::now();
    let mut received = false;
    loop {
        let deadline = last_message + dead_stream_timeout(heartbeat);
        tokio::select! {
            frame = route.frames.recv() => {
                let Some(frame) = frame else {
                    tracing::debug!(
                        server = %loop_config.server,
                        event = %loop_config.event,
                        "MCP events 路由已注销，结束推送循环"
                    );
                    return (SessionOutcome::Stopped, received);
                };
                received = true;
                last_message = peri_time::Instant::now();
                report_stream_overflow(pool, loop_config, route).await;
                if let Some(outcome) =
                    apply_frame(pool, loop_config, state, &mut heartbeat, frame).await
                {
                    return (outcome, received);
                }
            }
            result = &mut handle.rx => {
                return match result {
                    Ok(Ok(_)) => {
                        let (outcome, drained) =
                            drain_before_graceful_end(pool, loop_config, state, &mut heartbeat, route)
                                .await;
                        (outcome, received || drained)
                    }
                    Ok(Err(error)) => {
                        tracing::debug!(
                            server = %loop_config.server,
                            event = %loop_config.event,
                            error = %error,
                            "MCP events/stream 响应结束，按断流重连"
                        );
                        (SessionOutcome::Dead, received)
                    }
                    Err(_) => (SessionOutcome::Dead, received),
                };
            }
            _ = peri_time::sleep_until(deadline) => {
                tracing::warn!(
                    server = %loop_config.server,
                    event = %loop_config.event,
                    timeout_ms = dead_stream_timeout(heartbeat).as_millis() as u64,
                    "MCP events 推送流无心跳，按死流重连"
                );
                return (SessionOutcome::Dead, received);
            }
        }
    }
}

/// 应用一帧；返回 `Some` 表示该帧结束了本次会话。
async fn apply_frame(
    pool: &Arc<McpClientPool>,
    loop_config: &StreamLoop,
    state: &mut EventCursorState,
    heartbeat: &mut Duration,
    frame: StreamFrame,
) -> Option<SessionOutcome> {
    match frame {
        StreamFrame::Active {
            cursor,
            truncated,
            heartbeat_ms,
        } => {
            if let Some(granted) = heartbeat_ms {
                *heartbeat = granted_heartbeat(granted);
            }
            update_cursor(pool, loop_config, state, cursor, false);
            if truncated {
                let reminder = truncated_reminder(
                    &loop_config.server,
                    &loop_config.event,
                    DeliveryLabel::Stream,
                );
                pool.broadcast_event_reminder(
                    &loop_config.server,
                    "truncated",
                    MessageKind::Info,
                    reminder,
                )
                .await;
            }
            tracing::debug!(
                server = %loop_config.server,
                event = %loop_config.event,
                heartbeat_ms = heartbeat.as_millis() as u64,
                truncated,
                "MCP events 推送订阅已确认"
            );
        }
        StreamFrame::Event(occurrence) => {
            let cursor = occurrence.cursor.clone();
            pool.deliver_event_occurrences(
                &loop_config.server,
                &loop_config.event,
                DeliveryLabel::Stream,
                loop_config.kind,
                state,
                vec![occurrence],
            )
            .await;
            update_cursor(pool, loop_config, state, cursor, true);
        }
        StreamFrame::Heartbeat { cursor } => {
            update_cursor(pool, loop_config, state, cursor, false);
        }
        StreamFrame::Error { code, .. } => {
            tracing::debug!(
                server = %loop_config.server,
                event = %loop_config.event,
                code,
                "MCP events 单条事件失败（流保持）"
            );
        }
        StreamFrame::Terminated { code, .. } => {
            tracing::warn!(
                server = %loop_config.server,
                event = %loop_config.event,
                code,
                "MCP 事件订阅被 server 终止"
            );
            let reminder = terminated_reminder(&loop_config.server, &loop_config.event, code);
            pool.broadcast_event_reminder(
                &loop_config.server,
                "terminated",
                MessageKind::Info,
                reminder,
            )
            .await;
            return Some(SessionOutcome::Terminated);
        }
        StreamFrame::ListChanged => {
            tracing::debug!(
                server = %loop_config.server,
                "MCP events 类型集合变化（v1 不刷新）"
            );
        }
        StreamFrame::Malformed { method, reason } => {
            tracing::debug!(
                server = %loop_config.server,
                method,
                reason,
                "MCP events 通知形状不符，忽略"
            );
        }
    }
    None
}

/// `events/stream` 的最终结果可能先于异步分派的最后几条通知被观察到
/// （`terminated` 通常紧挨着结果发出）。给队列一个有界的静默窗口，
/// 避免把终止诊断或最后几条事件随会话退出丢掉。
async fn drain_before_graceful_end(
    pool: &Arc<McpClientPool>,
    loop_config: &StreamLoop,
    state: &mut EventCursorState,
    heartbeat: &mut Duration,
    route: &mut StreamRoute,
) -> (SessionOutcome, bool) {
    const QUIET: Duration = Duration::from_millis(10);
    const MAX_WAIT: Duration = Duration::from_millis(100);
    let started = peri_time::Instant::now();
    let mut quiet_since: Option<peri_time::Instant> = None;
    let mut received = false;
    loop {
        while let Ok(frame) = route.frames.try_recv() {
            received = true;
            quiet_since = None;
            report_stream_overflow(pool, loop_config, route).await;
            if let Some(outcome) = apply_frame(pool, loop_config, state, heartbeat, frame).await {
                return (outcome, received);
            }
        }
        let now = peri_time::Instant::now();
        if started.elapsed() >= MAX_WAIT {
            return (SessionOutcome::Finished, received);
        }
        match quiet_since {
            Some(since) if now.duration_since(since) >= QUIET => {
                return (SessionOutcome::Finished, received);
            }
            Some(_) => {}
            None => quiet_since = Some(now),
        }
        peri_time::sleep(Duration::from_millis(2)).await;
    }
}

/// 更新并持久化 cursor（`null` 清空：不支持 replay 的类型不得保留旧位置）。
///
/// `persist_when_unchanged` 用于事件投递：`state.recent` 的去重环可能已变化，
/// 即使 cursor 未变也必须落盘，避免重启后重放已投递事件。心跳 / `active`
/// 保持「cursor 未变则不写」的优化。
fn update_cursor(
    pool: &McpClientPool,
    loop_config: &StreamLoop,
    state: &mut EventCursorState,
    cursor: Option<String>,
    persist_when_unchanged: bool,
) {
    if state.cursor == cursor && !persist_when_unchanged {
        return;
    }
    state.cursor = cursor;
    pool.events_state.save(&loop_config.state_key, state);
}

/// 缓冲溢出 ⇒ 缺口诊断（走与 `truncated` 相同的 inbox 诊断路径）。
///
/// 一次溢出只报一条：`take_overflow` 读取即清零；后续再次溢出会重新报告。
pub(crate) async fn report_stream_overflow(
    pool: &Arc<McpClientPool>,
    loop_config: &StreamLoop,
    route: &StreamRoute,
) {
    if !route.take_overflow() {
        return;
    }
    tracing::warn!(
        server = %loop_config.server,
        event = %loop_config.event,
        "MCP events 推送缓冲溢出，部分通知已丢弃（cursor 可能越过它们）"
    );
    let reminder = stream_overflow_reminder(&loop_config.server, &loop_config.event);
    pool.broadcast_event_reminder(&loop_config.server, "gap", MessageKind::Info, reminder)
        .await;
}

/// 退避一次；重试耗尽返回 `false`（调用方退出循环）。
async fn backoff(loop_config: &StreamLoop, retries: &mut usize) -> bool {
    *retries += 1;
    if *retries > MAX_RETRIES {
        tracing::warn!(
            server = %loop_config.server,
            event = %loop_config.event,
            attempts = *retries - 1,
            "MCP 事件推送重连次数耗尽，退出订阅"
        );
        return false;
    }
    let delay = retry_delay(*retries) + Duration::from_millis(jitter_ms(1_000));
    tracing::debug!(
        server = %loop_config.server,
        event = %loop_config.event,
        attempt = *retries,
        delay_ms = delay.as_millis() as u64,
        "MCP 事件推送断流，带 jitter 退避后重连"
    );
    peri_time::sleep(delay).await;
    true
}
