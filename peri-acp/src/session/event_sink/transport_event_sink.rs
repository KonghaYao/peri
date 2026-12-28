//! Implementation of the APIs re-exported by the parent module.

use super::activity;
use super::async_trait;
use super::error;
use super::event;
use super::json;
use super::AcpTransport;
use super::Arc;
use super::CompactStrategy;
use super::DashMap;
use super::EventSink;
use super::EventSinkError;
use super::ExecutorEvent;
use super::PeriCaps;
use super::SessionUpdate;
use crate::host::live_delivery::{LiveDelivery, PublishOutcome};

/// Preserve producer identity in ACP's extension envelope without changing its payload.
pub(in super::super) fn attach_child_origin(
    payload: &mut serde_json::Value,
    origin: Option<&peri_acp_types::event::ChildEventOrigin>,
) {
    if let Some(origin) = origin {
        payload["_meta"]["peri"]["childRun"] = serde_json::json!(origin);
    }
}

/// Compact 提交事实的宿主观察者。
///
/// `CompactCompleted` 只表示“提交已发生、事件已产生”，不携带存储水位。窗口通知
/// 需要读取 Store 的精确边界并在 Host 侧发布，因此由宿主注入这个窄回调；事件
/// 序列化路径本身不查询存储。
///
/// 只有 Full 策略会触发回调：Micro/Smart 的投影变化不伪造 Full 检查点。
#[async_trait]
pub trait CompactCommitObserver: Send + Sync {
    async fn on_compact_committed(&self, session_id: &str);
}

/// The shared ACP v2 transport sends standard updates and negotiated Peri
/// notifications to both in-process and stdio clients.
pub struct TransportEventSink {
    pub(super) transport: std::sync::Arc<dyn AcpTransport>,
    pub(super) caps_registry: Arc<DashMap<String, PeriCaps>>,
    title: Option<crate::host::session_title::SessionTitle>,
    completion: Option<super::AttemptCompletion>,
    pending_probe: Option<crate::host::pending_continuation::PendingContinuationProbe>,
    /// 宿主注入的 Full Compact 提交观察者；None 时保持纯事件转发。
    pub(super) compact_commit_observer: Option<Arc<dyn CompactCommitObserver>>,
    /// History V2 实时投递注册表（连接级）；缺省不附加历史事件序号。
    pub(super) live_delivery: Option<Arc<LiveDelivery>>,
}

impl TransportEventSink {
    pub(crate) async fn push_execution_started(
        &self,
        session_id: &str,
        generation: &str,
        request_id: &str,
        kind: super::RunKind,
    ) -> Result<(), crate::transport::types::AcpError> {
        let Some(schema_two) = self
            .caps_registry
            .get(session_id)
            .map(|caps| caps.uses_event_schema_two())
        else {
            return Ok(());
        };
        let mut payload = json!({
            "sessionId": session_id,
            "update": {"sessionUpdate":"state_update", "state":"running"},
            "_meta": {"peri.requestId": request_id, "peri.generation": generation},
        });
        if schema_two {
            payload["_meta"]["peri.runKind"] = json!(kind.as_str());
        }
        self.transport
            .send_notification("session/update", payload)
            .await
    }

    pub(crate) async fn push_user_input_started(
        &self,
        session_id: &str,
        generation: &str,
        request_id: &str,
        kind: super::RunKind,
    ) -> Result<(), crate::transport::types::AcpError> {
        if !self
            .caps_registry
            .get(session_id)
            .is_some_and(|caps| caps.user_input_queue)
        {
            return Err(crate::transport::types::AcpError::new(
                -32601,
                "user input queue capability not negotiated",
            ));
        }
        self.push_execution_started(session_id, generation, request_id, kind)
            .await
    }

    pub(crate) fn with_pending_continuation(
        mut self,
        probe: crate::host::pending_continuation::PendingContinuationProbe,
    ) -> Self {
        self.pending_probe = Some(probe);
        self
    }

    #[must_use]
    pub fn new(
        transport: std::sync::Arc<dyn AcpTransport>,
        caps_registry: Arc<DashMap<String, PeriCaps>>,
    ) -> Self {
        Self {
            transport,
            caps_registry,
            compact_commit_observer: None,
            title: None,
            completion: None,
            pending_probe: None,
            live_delivery: None,
        }
    }

    pub(crate) fn with_completion(mut self, completion: Option<super::AttemptCompletion>) -> Self {
        self.completion = completion;
        self
    }

    pub(crate) fn with_session_title(
        mut self,
        title: crate::host::session_title::SessionTitle,
    ) -> Self {
        self.title = Some(title);
        self
    }

    /// 注入本连接/本会话的 History V2 实时投递注册表。
    ///
    /// 只有 V2 `session/resume` 成功装配的会话才有注册表；其余会话不调用本方法，
    /// `session/update` 的 wire 形状保持不变。
    pub(crate) fn with_live_delivery(mut self, live: Arc<LiveDelivery>) -> Self {
        self.live_delivery = Some(live);
        self
    }

    /// 注入 Full Compact 提交观察者。仅宿主装配路径使用；测试/轻量 sink 不注入时
    /// 行为与原来完全一致。
    pub fn with_compact_commit_observer(
        mut self,
        observer: Arc<dyn CompactCommitObserver>,
    ) -> Self {
        self.compact_commit_observer = Some(observer);
        self
    }

    /// Push a `{event, data}` custom event through `peri/unstable_event` channel.
    ///
    /// Used by the event router to emit new-protocol events alongside the
    /// existing `peri/agent_event` path. The envelope is a JSON-RPC notification:
    /// ```json
    /// {"jsonrpc":"2.0","method":"peri/unstable_event","params":{"event":"...","data":{...}}}
    /// ```
    pub async fn push_unstable_event(
        &self,
        session_id: &str,
        event: String,
        data: serde_json::Value,
    ) -> Result<(), crate::transport::types::AcpError> {
        let payload = json!({
            "sessionId": session_id,
            "event": event,
            "data": data,
        });
        self.transport
            .send_notification("peri/unstable_event", payload)
            .await
    }
}

impl TransportEventSink {
    pub(super) async fn push_system_reminder_with_origin(
        &self,
        session_id: &str,
        reminder: &peri_acp_types::system_reminder::SystemReminder,
        replay: bool,
        source_agent_id: Option<&str>,
        origin: Option<&peri_acp_types::event::ChildEventOrigin>,
    ) -> Result<(), EventSinkError> {
        // H8：客户端出口必须先按目标受众过滤；结构化事件与文本 fallback 使用
        // 同一条规则，fallback 不得绕过过滤下发 Model-only 内容。
        if !peri_acp_types::system_reminder::reminder_egress_allowed(
            reminder,
            peri_acp_types::system_reminder::ReminderAudience::Tui,
        ) {
            tracing::debug!(
                session_id = %session_id,
                source = %reminder.source,
                kind = %reminder.kind,
                delivery = ?reminder.delivery,
                replay,
                "system reminder is not addressed to the client audience; nothing is sent"
            );
            return Ok(());
        }
        let caps = self
            .caps_registry
            .get(session_id)
            .map(|caps| caps.clone())
            .unwrap_or_default();
        let (event, data) = if caps.system_reminder {
            // 转发展示归属（子 Agent 提醒）随结构化 DTO 一起下发；只影响客户端标注。
            let mut data = json!({ "reminder": reminder, "replay": replay });
            if let Some(agent_id) = source_agent_id {
                data["source_agent_id"] = json!(agent_id);
            }
            ("system-reminder", data)
        } else {
            (
                "system-reminder-fallback",
                json!({ "text": reminder.summary.as_deref().unwrap_or(&reminder.body), "replay": replay, "legacy": true }),
            )
        };
        let mut payload = json!({ "sessionId": session_id, "event": event, "data": data });
        attach_child_origin(&mut payload, origin);
        self.transport
            .send_notification("peri/unstable_event", payload)
            .await
            .map_err(|error| EventSinkError::new(format!("system reminder send failed: {error}")))
    }
}

#[async_trait]
impl EventSink for TransportEventSink {
    async fn push_system_reminder(
        &self,
        session_id: &str,
        reminder: &peri_acp_types::system_reminder::SystemReminder,
        replay: bool,
        source_agent_id: Option<&str>,
    ) -> Result<(), EventSinkError> {
        self.push_system_reminder_with_origin(session_id, reminder, replay, source_agent_id, None)
            .await
    }

    async fn push_event(
        &self,
        session_id: &str,
        event: &ExecutorEvent,
        context_window: u32,
    ) -> Result<(), EventSinkError> {
        let original_event = event;
        let origin = event.child_origin();
        let event = event.payload();
        if let (Some(naming), None, ExecutorEvent::UserInputDelivered { content, .. }) =
            (&self.title, origin, event)
        {
            naming.observe(content);
        }
        if matches!(event, ExecutorEvent::AgentExecutionFailed { .. }) {
            self.transport.observe_execution_failure(session_id).await;
        }
        if let ExecutorEvent::SystemReminder {
            reminder,
            source_agent_id,
        } = event
        {
            self.push_system_reminder_with_origin(
                session_id,
                reminder,
                false,
                source_agent_id.as_deref(),
                origin,
            )
            .await?;
            return Ok(());
        }
        // Full Compact 的 durable 提交事实不能等 prompt 收尾，也不能依赖后续
        // 展示事件是否送达。仅在策略为 Full 时触发；Micro/Smart 不伪造检查点。
        if let ExecutorEvent::CompactCompleted { strategy, .. } = event {
            if *strategy == CompactStrategy::Full {
                if let Some(observer) = &self.compact_commit_observer {
                    observer.on_compact_committed(session_id).await;
                }
            }
        }
        let caps = self
            .caps_registry
            .get(session_id)
            .map(|r| r.clone())
            .unwrap_or_else(|| {
                tracing::error!(
                    session_id = %session_id,
                    "session has no registered capabilities; suppressing Peri extensions"
                );
                PeriCaps::default()
            });
        // The mailbox publishes the start before execution is allowed to
        // continue. A later event-pump observation must not start a second turn.
        if matches!(event, ExecutorEvent::UserInputRunStarted { .. }) {
            return Ok(());
        }
        if matches!(
            event,
            ExecutorEvent::UserInputQueueChanged(_) | ExecutorEvent::UserInputDelivered { .. }
        ) {
            if caps.user_input_queue && caps.uses_event_schema_two() {
                self.push_agent_event(session_id, original_event).await?;
            }
            return Ok(());
        }
        tracing::debug!(
            target: "acp.event_sink",
            session_id = %session_id,
            caps_found = self.caps_registry.contains_key(session_id),
            "push_event: caps registry lookup"
        );
        let mapped = event::map_event(event, context_window, &caps);

        for m in mapped {
            // 1. session/update — 标准 ACP 通知（Category ①）
            for update in m.updates {
                // 只有 transcript 内容更新进入 V2 实时交付序列；命令/配置/用量等
                // 通知保持原样（结构判定见 `is_transcript_update`）。
                let transcript = is_transcript_update(&update);
                let update_value = match serde_json::to_value(&update) {
                    Ok(p) => p,
                    Err(e) => {
                        error!(error = %e, "EventSink: serialize SessionUpdate failed");
                        return Err(EventSinkError::new(format!(
                            "serialize session update failed: {e}"
                        )));
                    }
                };
                // Wrap in {"update": ..., "sessionId": ...} format expected by
                // handle_session_update_peri on the TUI side.
                let mut payload = serde_json::json!({
                    "sessionId": session_id,
                    "update": update_value,
                });
                // Inject _peri metadata for TUI consumption (source_agent_id)
                tracing::debug!(
                    target: "acp.event_sink",
                    session_id = %session_id,
                    mapped.source_agent_id = ?m.source_agent_id,
                    "push_event: source_agent_id injection"
                );
                // ACP reserves params._meta for extension metadata and typed SDKs preserve it.
                // The source identity is routing semantics, so it is not capability-gated.
                if let Some(ref aid) = m.source_agent_id {
                    if let serde_json::Value::Object(ref mut map) = payload {
                        map.insert(
                            "_meta".to_string(),
                            json!({
                                "peri": { "sourceAgentId": aid }
                            }),
                        );
                    }
                }
                attach_child_origin(&mut payload, origin);
                let payload = match (&self.live_delivery, transcript) {
                    (Some(live), true) => match live.publish(session_id, payload) {
                        PublishOutcome::Send(payload) => Some(payload),
                        PublishOutcome::Buffered => None,
                        PublishOutcome::Overflow => {
                            // 客户端会因序号缺口进入 detached；服务端只记录，不阻塞
                            // 发送路径，也不伪装连续。
                            tracing::warn!(
                                session_id = %session_id,
                                "history v2 live buffer overflow; dropped oldest update"
                            );
                            None
                        }
                    },
                    _ => Some(payload),
                };
                let Some(payload) = payload else {
                    continue;
                };
                self.transport
                    .send_notification("session/update", payload)
                    .await
                    .map_err(|error| {
                        EventSinkError::new(format!("session/update send failed: {error}"))
                    })?;
            }
        }

        if caps.agent_activity && caps.uses_event_schema_two() {
            if let Some(activity) = activity::map_agent_activity(event) {
                if let Err(error) = self
                    .transport
                    .send_notification(
                        "peri/agent_activity",
                        json!({ "sessionId": session_id, "activity": activity }),
                    )
                    .await
                {
                    tracing::trace!(
                        session_id = %session_id,
                        error = %error,
                        "EventSink: agent activity send failed (non-critical)"
                    );
                }
            }
        }

        // 2. peri/agent_event — TUI 专用通知（Category ③）
        // SubagentStarted/SubagentStopped 等事件不产生 SessionUpdate，
        // 但必须通过 peri/agent_event 通道送达 TUI 以创建/销毁 SubAgentGroup 容器。
        if caps.agent_event && caps.uses_event_schema_two() {
            self.push_agent_event(session_id, original_event).await?;
        }
        Ok(())
    }

    // Foreground completion is a standard ACP state transition. Only the
    // correlation id is Peri-specific. Never resurrect a detached session.
    async fn push_done(&self, session_id: &str, stop_reason: &str, request_id: Option<&str>) {
        let Some(schema_two) = self
            .caps_registry
            .get(session_id)
            .map(|caps| caps.uses_event_schema_two())
        else {
            return;
        };
        let mut payload = json!({"sessionId":session_id, "update":super::idle_update(stop_reason)});
        if let Some(id) = request_id {
            payload["_meta"] = json!({"peri.requestId":id});
        }
        if let Some(completion) = &self.completion {
            *completion.0.lock() = Some((payload, schema_two));
            return;
        }
        if schema_two {
            let expected = match &self.pending_probe {
                Some(probe) => probe.pending_continuation(session_id).await,
                None => {
                    tracing::warn!(%session_id, "未注入续跑探针，保守上报 pendingContinuation");
                    true
                }
            };
            super::set_pending_continuation(&mut payload, expected);
        }
        if let Err(error) = self
            .transport
            .send_notification("session/update", payload)
            .await
        {
            error!(%session_id, %error, "failed to publish idle state");
        }
    }

    async fn push_unstable_event(&self, session_id: &str, event: String, data: serde_json::Value) {
        let caps = self
            .caps_registry
            .get(session_id)
            .map(|r| r.clone())
            .unwrap_or_else(|| {
                tracing::error!(
                    session_id = %session_id,
                    "session has no registered capabilities; suppressing Peri extensions"
                );
                PeriCaps::default()
            });
        if !caps.unstable_event {
            tracing::warn!(
                session_id = %session_id,
                event_name = %event,
                "[caps] push_unstable_event: unstable_event cap not declared, event dropped"
            );
            return;
        }
        if let Err(e) = TransportEventSink::push_unstable_event(self, session_id, event, data).await
        {
            tracing::trace!(
                session_id = %session_id,
                error = %e,
                "EventSink: push_unstable_event failed (non-critical)"
            );
        }
    }

    async fn push_session_update(&self, session_id: &str, update: serde_json::Value) {
        let transcript = serde_json::from_value::<SessionUpdate>(update.clone())
            .map(|update| is_transcript_update(&update))
            .unwrap_or(false);
        let payload = serde_json::json!({
            "sessionId": session_id,
            "update": update,
        });
        let payload = match (&self.live_delivery, transcript) {
            (Some(live), true) => match live.publish(session_id, payload) {
                PublishOutcome::Send(payload) => Some(payload),
                PublishOutcome::Buffered => None,
                PublishOutcome::Overflow => {
                    tracing::warn!(
                        session_id = %session_id,
                        "history v2 live buffer overflow; dropped oldest update"
                    );
                    None
                }
            },
            _ => Some(payload),
        };
        let Some(payload) = payload else {
            return;
        };
        let _ = self
            .transport
            .send_notification("session/update", payload)
            .await;
    }
}

/// 会改变 transcript 内容的标准 `session/update` 变体。
///
/// 使用协议枚举判定而不是解析后的字符串黑名单：新增的非正文变体默认不进入
/// V2 实时投递序列（命令、配置、用量、计划与会话信息都由各自通道维护）。
fn is_transcript_update(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::AgentMessageChunk(_)
            | SessionUpdate::AgentThoughtChunk(_)
            | SessionUpdate::UserMessageChunk(_)
            | SessionUpdate::ToolCallUpdate(_)
    )
}
