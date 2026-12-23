//! Ordered transport reception, wire decoding, and reverse-request admission.

use std::sync::Arc;

use peri_acp::event::AcpEvent;
use peri_acp::transport::AcpTransport;
use peri_acp::transport::mpsc::MpscClientTransport;
use peri_acp::transport::types::IncomingMessage;
use peri_acp::transport::types::RequestId;

use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{debug, error, warn};

use super::super::interaction_lifecycle::{
    ClaimCause, ClaimedInteraction, InteractionExpiryReason, InteractionLifecycle,
    InteractionOwner, InteractionUiOutcome, OrdinaryDecision, RegisterDecision,
    ReverseInteractionKind,
};

use super::{AcpNotification, AcpTuiClient};

impl ReverseInteractionKind {
    fn from_method(method: &str) -> Option<Self> {
        match method {
            "session/request_permission" => Some(Self::Permission),
            "elicitation/create" => Some(Self::Elicitation),
            _ => None,
        }
    }

    #[must_use]
    fn notification(
        self,
        owner: InteractionOwner,
        request_id_json: String,
        params: Value,
    ) -> AcpNotification {
        match self {
            Self::Permission => AcpNotification::RequestPermission {
                owner,
                request_id_json,
                params,
            },
            Self::Elicitation => AcpNotification::Elicitation {
                owner,
                request_id_json,
                params,
            },
        }
    }

    fn cancellation_response(self) -> Value {
        match self {
            Self::Permission => super::super::interaction_response::permission_cancelled_response(),
            Self::Elicitation => super::super::interaction_response::elicitation_cancel_response(),
        }
    }

    #[must_use]
    fn method(self) -> &'static str {
        match self {
            Self::Permission => "session/request_permission",
            Self::Elicitation => "elicitation/create",
        }
    }
}

fn nonempty_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

pub(super) fn plan_reverse_request(
    method: &str,
    id: RequestId,
    params: Value,
    lifecycle: &InteractionLifecycle,
) -> Option<RegisterDecision> {
    let kind = ReverseInteractionKind::from_method(method)?;
    let session_id = if params.get("session_id").is_none() {
        nonempty_string(params.get("sessionId")).map(str::to_owned)
    } else {
        None
    };
    Some(lifecycle.register_reverse(kind, id, session_id.as_deref(), params))
}

/// 非阻塞投递。队列满意味着 UI 已无法在固定保留内消费：关闭连接并记录
/// 告警，而不是静默丢事件或让 pump 无限等待（后者会在持有 operation gate
/// 时与 bridge 的权限发布互相等待）。
pub(super) fn deliver_or_close(
    transport: &MpscClientTransport,
    notification_tx: &mpsc::Sender<AcpNotification>,
    notification: AcpNotification,
) -> bool {
    match notification_tx.try_send(notification) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => {
            error!(
                event = "acp_client_notification_backpressure",
                capacity = super::NOTIFICATION_QUEUE_CAPACITY,
                "客户端通知队列已满，关闭连接以避免无界增长"
            );
            transport.close();
            false
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

impl AcpTuiClient {
    /// Spawn the notification pump as a tokio task. Consumes the notification
    /// sender and clones of transport/session state.
    ///
    /// `notification_tx` 由 pump task 独占持有：禁止克隆到 struct/全局/任何
    /// 长生命周期对象，否则 channel 不再随 pump 退出关闭，notifier 的
    /// recv-None 兜底失效（Issue 2）。从 client 主动发通知走显式参数传递。
    pub fn spawn_pump(&self, notification_tx: mpsc::Sender<AcpNotification>) {
        let transport = self.transport.clone();
        let lifecycle = self.lifecycle.clone();
        let user_input_queue = self.user_input_queue.clone();
        *self
            .notification_weak
            .lock()
            .expect("notification_weak mutex must not be poisoned") =
            Some(notification_tx.downgrade());
        tokio::spawn(async move {
            Self::run_pump(transport, notification_tx, lifecycle, user_input_queue).await;
        });
    }

    /// 检查 session_id 是否匹配当前会话。
    ///
    /// 当 `current_session_id` 为 `None`（首次连接、尚未创建会话）时返回 `true`，
    /// 确保 `AvailableCommandsUpdate` 等初始化通知不被丢弃。
    /// 当已设置会话后，严格按 session_id 过滤。
    /// 已删除会话（黑名单）一律返回 `false`——优先级高于 None 放行语义（M3）。
    fn deliver_ordinary(
        lifecycle: &InteractionLifecycle,
        transport: &MpscClientTransport,
        notification_tx: &mpsc::Sender<AcpNotification>,
        session_id: String,
        notification: AcpNotification,
    ) {
        match lifecycle.route_ordinary(session_id, notification) {
            OrdinaryDecision::Forward(notification) => {
                deliver_or_close(transport, notification_tx, *notification);
            }
            OrdinaryDecision::Buffered | OrdinaryDecision::Drop => {}
        }
    }

    // ── Pump ──

    /// Background task that polls the transport and dispatches notifications.
    async fn run_pump(
        transport: Arc<MpscClientTransport>,
        notification_tx: mpsc::Sender<AcpNotification>,
        lifecycle: InteractionLifecycle,
        user_input_queue: Arc<std::sync::atomic::AtomicBool>,
    ) {
        let mut event_count: u64 = 0;
        loop {
            let msg = transport.recv().await;
            match msg {
                Some(IncomingMessage::Notification { method, mut params }) => {
                    // 服务端撤销挂起请求（提问超时）：按 wire id 认领并结算，
                    // 关闭问答面板/交互块，让后续输入恢复为普通 prompt。
                    if method
                        == agent_client_protocol_schema::v2::PROTOCOL_LEVEL_METHOD_NAMES
                            .cancel_request
                    {
                        let request_id = params.get("requestId").and_then(|value| {
                            serde_json::from_value::<RequestId>(value.clone()).ok()
                        });
                        if let Some(request_id) = request_id {
                            let _gate = lifecycle.operation_gate().lock().await;
                            if let Some(claim) = lifecycle
                                .claim_by_request_id(&request_id, ClaimCause::ServerCancelled)
                            {
                                Self::settle_claims(&transport, &notification_tx, vec![claim])
                                    .await;
                            }
                        }
                        continue;
                    }
                    let view_epoch = crate::kit::atoms::BRIDGE_RESET_COUNTER.get();
                    let child_origin = match params.pointer("/_meta/peri/childRun") {
                        None => None,
                        Some(value) => match serde_json::from_value::<
                            peri_acp_types::event::ChildEventOrigin,
                        >(value.clone())
                        {
                            Ok(origin) if origin.valid() => Some(origin),
                            _ => {
                                warn!(
                                    "ACP child event has invalid producer identity; event ignored"
                                );
                                continue;
                            }
                        },
                    };
                    if method == "peri/agent_event" {
                        event_count += 1;
                        // An empty sessionId explicitly denotes a connection-wide event.
                        let Some(session_id) = params
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                        else {
                            warn!("ACP client pump: agent_event is missing sessionId");
                            continue;
                        };
                        let Some(payload) = params.get_mut("event").filter(|v| v.is_object())
                        else {
                            warn!("ACP client pump: agent_event requires an event object");
                            continue;
                        };
                        match serde_json::from_value::<AcpEvent>(payload.take()) {
                            Ok(event) => {
                                if let AcpEvent::UserInputDelivered { generation, .. } = &event {
                                    let _gate = lifecycle.operation_gate().lock().await;
                                    if user_input_queue.load(std::sync::atomic::Ordering::Acquire)
                                        && lifecycle
                                            .matches_user_input_generation(&session_id, generation)
                                    {
                                        deliver_or_close(
                                            &transport,
                                            &notification_tx,
                                            AcpNotification::AgentEvent { session_id, event }
                                                .with_child_origin(
                                                    child_origin.clone(),
                                                    view_epoch,
                                                ),
                                        );
                                    }
                                    continue;
                                }
                                debug!(
                                    event_count = event_count,
                                    session_id = %session_id,
                                    "ACP client pump: received agent_event"
                                );
                                Self::deliver_ordinary(
                                    &lifecycle,
                                    &transport,
                                    &notification_tx,
                                    session_id.clone(),
                                    AcpNotification::AgentEvent { session_id, event }
                                        .with_child_origin(child_origin.clone(), view_epoch),
                                );
                            }
                            Err(e) => {
                                error!(
                                    event_count = event_count,
                                    error = %e,
                                    "ACP client pump: failed to parse AcpEvent — event LOST"
                                );
                                deliver_or_close(
                                    &transport,
                                    &notification_tx,
                                    AcpNotification::Other {
                                        msg: format!("failed to parse AcpEvent: {e}"),
                                    },
                                );
                            }
                        }
                    } else if method
                        == peri_acp_types::history_common::HISTORY_LOAD_COMPLETED_NOTIFICATION
                    {
                        let session_id =
                            nonempty_string(params.get("sessionId")).map(str::to_owned);
                        let load_generation =
                            nonempty_string(params.get("loadGeneration")).map(str::to_owned);
                        match (session_id, load_generation) {
                            (Some(session_id), Some(load_generation)) => {
                                Self::deliver_ordinary(
                                    &lifecycle,
                                    &transport,
                                    &notification_tx,
                                    session_id.clone(),
                                    AcpNotification::HistoryLoadCompleted {
                                        session_id,
                                        load_generation,
                                    },
                                );
                            }
                            _ => warn!(
                                "ACP client pump: history_load_completed is missing sessionId or loadGeneration"
                            ),
                        }
                    } else if method == "peri/history_committed" {
                        let session_id = params
                            .get("sessionId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        debug!(
                            session_id = %session_id,
                            "ACP client pump: received history_committed"
                        );
                        Self::deliver_ordinary(
                            &lifecycle,
                            &transport,
                            &notification_tx,
                            session_id.clone(),
                            AcpNotification::HistoryCommitted { session_id, params },
                        );
                    } else if method == "peri/agent_activity" {
                        // Compact GUI projection. The TUI already owns richer
                        // native event rendering, so consume this negotiated
                        // duplicate without forwarding it into the UI loop.
                        debug!("ACP client pump: ignoring duplicate agent activity projection");
                    } else if method == "session/update" {
                        let Some(session_id) =
                            nonempty_string(params.get("sessionId")).map(str::to_owned)
                        else {
                            warn!("ACP client pump: session/update is missing sessionId");
                            continue;
                        };
                        // A replay can include both ends of an earlier turn. Neither
                        // can transfer ownership of the current turn's interactions.
                        let live_root_state = child_origin.is_none()
                            && params["update"]["sessionUpdate"] == "state_update"
                            && params["_meta"]["periReplay"] != true
                            && params["update"]["_meta"]["periReplay"] != true;
                        // Only an identified root start opens a new execution.
                        // Ordinary running updates also follow interactive responses.
                        if live_root_state
                            && params["update"]["state"] == "running"
                            && let Some(run_kind @ ("execution" | "queued")) =
                                nonempty_string(params.pointer("/_meta/peri.runKind"))
                            && let Some(generation) =
                                nonempty_string(params.pointer("/_meta/peri.generation"))
                            && let Some(request_id) =
                                nonempty_string(params.pointer("/_meta/peri.requestId"))
                        {
                            let managed_start = run_kind == "queued";
                            if managed_start
                                && !user_input_queue.load(std::sync::atomic::Ordering::Acquire)
                            {
                                continue;
                            }
                            let _gate = lifecycle.operation_gate().lock().await;
                            if !lifecycle.matches_user_input_generation(&session_id, generation) {
                                if managed_start
                                    || lifecycle
                                        .user_input_snapshot_identity(&session_id)
                                        .is_some()
                                {
                                    continue;
                                }
                                let Some((stable_session, local_generation)) =
                                    lifecycle.stable_identity()
                                else {
                                    continue;
                                };
                                if stable_session != session_id
                                    || !lifecycle.bind_user_input_generation(
                                        &session_id,
                                        local_generation,
                                        generation,
                                    )
                                {
                                    continue;
                                }
                            }
                            let Some(claims) = lifecycle.open_execution(
                                &session_id,
                                generation,
                                request_id,
                                managed_start,
                            ) else {
                                continue;
                            };
                            Self::settle_claims(&transport, &notification_tx, claims).await;
                            let event = if managed_start {
                                AcpEvent::UserInputRunStarted {
                                    generation: generation.to_owned(),
                                    request_id: request_id.to_owned(),
                                }
                            } else {
                                AcpEvent::ExecutionStarted {
                                    generation: generation.to_owned(),
                                    request_id: request_id.to_owned(),
                                }
                            };
                            Self::deliver_ordinary(
                                &lifecycle,
                                &transport,
                                &notification_tx,
                                session_id.clone(),
                                AcpNotification::AgentEvent { session_id, event },
                            );
                            continue;
                        }
                        // An idle snapshot without a stop reason is not a completed turn.
                        // A child run must never settle its parent's interactions.
                        if live_root_state
                            && params["update"]["state"] == "idle"
                            && let Some(reason) =
                                nonempty_string(params.pointer("/update/stopReason"))
                        {
                            let stop_reason = reason.to_owned();
                            let request_id =
                                nonempty_string(params.pointer("/_meta/peri.requestId"))
                                    .map(str::to_owned);
                            let _gate = lifecycle.operation_gate().lock().await;
                            if !lifecycle
                                .should_forward_prompt_terminal(&session_id, request_id.as_deref())
                            {
                                continue;
                            }
                            debug!(
                                session_id = %session_id,
                                total_events = event_count,
                                "ACP client pump: foreground work ended"
                            );
                            let claims = lifecycle
                                .close_prompt_by_wire_identity(&session_id, request_id.as_deref());
                            Self::settle_claims(&transport, &notification_tx, claims).await;
                            Self::deliver_ordinary(
                                &lifecycle,
                                &transport,
                                &notification_tx,
                                session_id.clone(),
                                AcpNotification::AgentDone {
                                    session_id,
                                    stop_reason,
                                    request_id,
                                },
                            );
                            continue;
                        }
                        Self::deliver_ordinary(
                            &lifecycle,
                            &transport,
                            &notification_tx,
                            session_id.clone(),
                            AcpNotification::SessionUpdate { session_id, params }
                                .with_child_origin(child_origin.clone(), view_epoch),
                        );
                    } else if method == "peri/unstable_event" {
                        let session_id = params
                            .get("sessionId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let event = params
                            .get("event")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let data = params.get("data").cloned().unwrap_or(Value::Null);
                        debug!(
                            session_id = %session_id,
                            event = %event,
                            "ACP client pump: received unstable_event"
                        );
                        Self::deliver_ordinary(
                            &lifecycle,
                            &transport,
                            &notification_tx,
                            session_id.clone(),
                            AcpNotification::UnstableEvent {
                                session_id,
                                event,
                                data,
                            }
                            .with_child_origin(child_origin.clone(), view_epoch),
                        );
                    } else if method == "peri/prediction_ready" {
                        let session_id = params
                            .get("sessionId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let text = params
                            .get("text")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let actions = params
                            .get("actions")
                            .and_then(|v| {
                                serde_json::from_value::<Vec<PredictionAction>>(v.clone()).ok()
                            })
                            .unwrap_or_default();
                        if !actions.is_empty() || !text.is_empty() {
                            Self::deliver_ordinary(
                                &lifecycle,
                                &transport,
                                &notification_tx,
                                session_id.clone(),
                                AcpNotification::PredictionReady {
                                    session_id,
                                    text,
                                    actions,
                                },
                            );
                        }
                    } else if method.starts_with("notifications/peri/") {
                        let session_id = params
                            .get("sessionId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        Self::deliver_ordinary(
                            &lifecycle,
                            &transport,
                            &notification_tx,
                            session_id.clone(),
                            AcpNotification::Peri {
                                session_id,
                                method,
                                params,
                            },
                        );
                    } else {
                        deliver_or_close(
                            &transport,
                            &notification_tx,
                            AcpNotification::Other {
                                msg: format!("notification: {method}"),
                            },
                        );
                    }
                }
                Some(IncomingMessage::Request { id, method, params }) => {
                    let _gate = if user_input_queue.load(std::sync::atomic::Ordering::Acquire) {
                        Some(lifecycle.operation_gate().lock().await)
                    } else {
                        None
                    };
                    match plan_reverse_request(&method, id, params, &lifecycle) {
                        Some(RegisterDecision::Settle { kind, id }) => {
                            Self::settle_reverse_request(&transport, kind, id).await;
                        }
                        Some(RegisterDecision::Forward(registered)) => {
                            let owner = registered.owner.clone();
                            let kind = owner.kind;
                            if !deliver_or_close(
                                &transport,
                                &notification_tx,
                                kind.notification(
                                    registered.owner,
                                    registered.request_id_json,
                                    registered.params,
                                ),
                            ) && let Some(claimed) =
                                lifecycle.claim(&owner, ClaimCause::BridgeReject)
                            {
                                Self::settle_claims(&transport, &notification_tx, vec![claimed])
                                    .await;
                            }
                        }
                        None => {
                            deliver_or_close(
                                &transport,
                                &notification_tx,
                                AcpNotification::Other {
                                    msg: format!("request: {method}"),
                                },
                            );
                        }
                    }
                }
                Some(IncomingMessage::Response { .. }) => {}
                None => {
                    debug!("ACP client pump: transport closed, exiting");
                    let _operation = lifecycle.operation_gate().lock().await;
                    let claims = lifecycle.transport_terminal();
                    for claim in claims {
                        deliver_or_close(
                            &transport,
                            &notification_tx,
                            AcpNotification::InteractionTerminal {
                                owner: claim.owner,
                                outcome: InteractionUiOutcome::Expired {
                                    reason: InteractionExpiryReason::TransportTerminal,
                                },
                            },
                        );
                    }
                    break;
                }
            }
        }
    }

    async fn settle_reverse_request(
        transport: &MpscClientTransport,
        kind: ReverseInteractionKind,
        id: RequestId,
    ) {
        if let Err(error) = transport
            .send_response(id, Ok(kind.cancellation_response()))
            .await
        {
            warn!(
                method = kind.method(),
                error = %error,
                "ACP client pump: failed to settle reverse request"
            );
        }
    }

    async fn settle_claims(
        transport: &MpscClientTransport,
        notification_tx: &mpsc::Sender<AcpNotification>,
        claims: Vec<ClaimedInteraction>,
    ) {
        for claim in claims {
            let response = match claim.owner.kind {
                ReverseInteractionKind::Permission => {
                    super::super::interaction_response::permission_cancelled_response()
                }
                ReverseInteractionKind::Elicitation => {
                    super::super::interaction_response::elicitation_cancel_response()
                }
            };
            let outcome = match transport
                .send_response(claim.request_id, Ok(response))
                .await
            {
                Ok(()) => InteractionUiOutcome::Expired {
                    reason: super::super::interaction_settlement::expiry_for_cause(claim.cause),
                },
                Err(error) => {
                    warn!(error = %error, "failed to settle claimed reverse interaction");
                    InteractionUiOutcome::Expired {
                        reason: InteractionExpiryReason::ResponseTransportFailed,
                    }
                }
            };
            deliver_or_close(
                transport,
                notification_tx,
                AcpNotification::InteractionTerminal {
                    owner: claim.owner,
                    outcome,
                },
            );
        }
    }

    /// 立即投递客户端自己合成、不经过 wire 路由的通知。
    pub(super) fn deliver_immediate(&self, notification: AcpNotification) {
        let weak = self
            .notification_weak
            .lock()
            .expect("notification_weak mutex must not be poisoned")
            .clone();
        if let Some(weak) = weak
            && let Some(tx) = weak.upgrade()
        {
            deliver_or_close(&self.transport, &tx, notification);
        }
    }

    /// 逐批投递初始化期间缓存的通知，直到 lifecycle 确认队列为空。
    ///
    /// 取批与 pending 清除由 [`InteractionLifecycle::take_buffered_batch`] 在同一
    /// 临界区完成：投递当前批时到达的新通知会进入下一批，因而不会插到旧帧之前。
    pub(super) fn flush_buffered(&self) {
        let weak = self
            .notification_weak
            .lock()
            .expect("notification_weak mutex must not be poisoned")
            .clone();
        let tx = weak.and_then(|weak| weak.upgrade());
        while let Some(notifications) = self.lifecycle.take_buffered_batch() {
            let Some(tx) = tx.as_ref() else {
                continue;
            };
            for notification in notifications {
                if !deliver_or_close(&self.transport, tx, notification) {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "user_input_run_test.rs"]
mod user_input_run_tests;

use peri_acp_types::event_data::PredictionAction;
