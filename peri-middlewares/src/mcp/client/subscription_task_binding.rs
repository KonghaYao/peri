use crate::mcp::client::McpClientPool;
use peri_acp_types::event::BackgroundTaskResult;
use peri_acp_types::session::{MessageKind, MessageSource};
use peri_acp_types::system_reminder::{
    ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
    ReminderSource as CanonicalReminderSource, SystemReminder, TrustedSystemReminderFactory,
    SYSTEM_REMINDER_VERSION,
};
use peri_acp_types::tasks::{BgTaskKind, ExternalTaskOwner, ExternalTaskRegistration, TaskManager};
use rmcp::model::{CancelTaskParams, CancelTaskRequest, ClientRequest, ServerResult};
use rmcp::service::PeerRequestOptions;
use serde_json::json;

use crate::mcp::client::MCP_TASK_CANCEL_TIMEOUT;
use std::sync::Arc;

impl McpClientPool {
    /// Deliver a terminal reminder to the session that initiated the task.
    ///
    /// `result.task_id` is the session-local public id (same as the start receipt
    /// and Tasks panel); `remote_task_id` is the MCP owner's id, kept in metadata
    /// for `tasks/get` and other owner-side operations.
    ///
    /// Delivery is the canonical commit (idempotent by delivery ID); the queue
    /// push only wakes a live initiator. A registered session inbox is preferred
    /// for the wake because it carries the executor wake handle; otherwise the
    /// delivery route lands the reminder in the initiator's own queue.
    ///
    /// Monitor tasks also wake on every terminal state: the reminder reports
    /// the outcome and carries any alert counts merged by the subscription. An
    /// offline monitor initiator drops that wake instead of failing, because a
    /// dropped wake must never block settlement.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn deliver_task_reminder(
        &self,
        target_session: &str,
        owner_session: &str,
        server: &str,
        result: &BackgroundTaskResult,
        kind: BgTaskKind,
        delivery_id: peri_acp_types::messages::MessageId,
        delivery: Option<&Arc<dyn peri_acp_types::tasks::TaskTerminalDelivery>>,
        remote_task_id: &str,
    ) -> Result<(), String> {
        // 按 server 身份判定：`monitor` 是保留 builtin 实例名；连接句柄的
        // `ConfigSource::Builtin { instance }` 是权威身份（用户配置无法伪造），
        // 因此其他 MCP 实例（workspace / workflow 等）的终态投递语义不变。
        let is_monitor = self.is_monitor_server(server);
        let is_shell = kind == BgTaskKind::Shell;
        let outcome = result.outcome_label();
        // 标题与正文共用同一终态标签：失败/超时/unresolved 不得显示为已完成。
        let summary = if is_monitor {
            format!("Monitor task {outcome}")
        } else if is_shell {
            format!("Shell task {outcome}")
        } else if outcome == "succeeded" {
            "MCP task completed".to_string()
        } else {
            format!("MCP task {outcome}")
        };
        let source = if is_shell {
            MessageSource::ShellComplete
        } else {
            MessageSource::McpNotification
        };
        let reminder = TrustedSystemReminderFactory::for_producer()
            .construct(SystemReminder {
                version: SYSTEM_REMINDER_VERSION,
                category: if is_shell {
                    ReminderCategory::Task
                } else {
                    ReminderCategory::ExternalEvent
                },
                source: CanonicalReminderSource(if is_shell { "shell" } else { "mcp" }.into()),
                kind: if result.success {
                    "completed"
                } else {
                    "failed"
                }
                .into(),
                severity: if result.success {
                    ReminderSeverity::Info
                } else {
                    ReminderSeverity::Error
                },
                delivery: if is_shell {
                    ReminderDelivery::Configurable
                } else {
                    ReminderDelivery::Required
                },
                audiences: ReminderAudiences(vec![
                    ReminderAudience::Model,
                    ReminderAudience::Tui,
                    ReminderAudience::Automation,
                ]),
                body: if is_shell {
                    result.to_notification()
                } else if is_monitor {
                    // The host public id is not accepted by the monitor tools,
                    // so the wake itself must name the monitor task the model
                    // has to read; the settlement output follows unchanged.
                    format!("Monitor task {remote_task_id}.\n{}", result.output)
                } else {
                    result.output.clone()
                },
                summary: Some(summary),
                metadata: json!({
                    "server": server,
                    "task_id": result.task_id,
                    "remote_task_id": remote_task_id,
                    "initiator": target_session,
                    "task_owner": owner_session,
                    "delivery": "initiator",
                }),
            })
            .map_err(|error| error.to_string())?;
        if let Some(delivery) = delivery {
            delivery
                .deliver(delivery_id, &reminder, source.clone())
                .await?;
            return Ok(());
        }
        let inbox = self.session_bindings.read().inbox(target_session);
        if let Some(inbox) = inbox {
            let pushed = inbox
                .push_system_reminder_with_delivery_id(
                    MessageKind::Defer,
                    source,
                    reminder,
                    delivery_id,
                )
                .await;
            if let Err(error) = pushed {
                if !is_monitor {
                    return Err(error.to_string());
                }
                // The monitor wake is best-effort even for a live inbox: a
                // failed push must not leave the task unsettled and retrying.
                tracing::warn!(
                    session_id = %target_session,
                    task_id = %result.task_id,
                    server = %server,
                    %error,
                    "monitor terminal wake dropped after inbox push failure"
                );
            }
            return Ok(());
        }
        if delivery.is_some() {
            // Canonical commit already landed; the queue wake is best-effort.
            return Ok(());
        }
        if is_monitor {
            // Best-effort terminal wake: dropping it must not block settlement
            // or trigger an unbounded settlement retry.
            tracing::warn!(
                session_id = %target_session,
                task_id = %result.task_id,
                server = %server,
                "monitor terminal reminder dropped: initiating session inbox is gone"
            );
            return Ok(());
        }
        Err("session inbox unavailable".to_owned())
    }
    // 外部任务登记事实来自跨层调用，字段固定且按调用顺序直传；与下面的
    // external_task_registration 共用同一组参数，不为此再拆一层结构。
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub(crate) fn register_external_task(
        self: &Arc<Self>,
        session_id: &str,
        initiator_session_id: Option<&str>,
        delivery: Option<Arc<dyn peri_acp_types::tasks::TaskTerminalDelivery>>,
        server: &str,
        raw_task_id: &str,
        kind: BgTaskKind,
        summary: &str,
        owner_scoped: bool,
        started_at: &str,
    ) -> Result<peri_acp_types::tasks::TaskRegistrationTicket, String> {
        let (manager, request) = self.external_task_registration(
            session_id,
            initiator_session_id,
            delivery,
            server,
            raw_task_id,
            kind,
            summary,
            owner_scoped,
            started_at,
        )?;
        manager.register_external(request)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn external_task_registration(
        self: &Arc<Self>,
        session_id: &str,
        initiator_session_id: Option<&str>,
        delivery: Option<Arc<dyn peri_acp_types::tasks::TaskTerminalDelivery>>,
        server: &str,
        raw_task_id: &str,
        kind: BgTaskKind,
        summary: &str,
        owner_scoped: bool,
        started_at: &str,
    ) -> Result<(Arc<dyn TaskManager>, ExternalTaskRegistration), String> {
        let initiator_session_id = initiator_session_id
            .filter(|initiator| !initiator.is_empty())
            .ok_or_else(|| "Unroutable: external task initiator missing".to_owned())?;
        if initiator_session_id != session_id {
            return Err("Unroutable: task catalog must belong to the initiator".into());
        }
        let manager = self
            .session_bindings
            .read()
            .manager(session_id)
            .ok_or_else(|| "session task manager unavailable".to_owned())?;
        let raw_id_for_cancel = raw_task_id.to_owned();
        let meta = owner_scoped
            .then(|| self.task_owner_meta_for(server, session_id))
            .flatten();
        if owner_scoped && meta.is_none() {
            return Err("session task owner unavailable".into());
        }
        let weak_for_cancel = Arc::downgrade(self);
        let server_for_cancel = server.to_owned();
        let cancel = Arc::new(move || {
            let weak = weak_for_cancel.clone();
            let server = server_for_cancel.clone();
            let raw_id = raw_id_for_cancel.clone();
            let meta = meta.clone();
            Box::pin(async move {
                let pool = weak
                    .upgrade()
                    .ok_or_else(|| "MCP pool unavailable".to_owned())?;
                let peer = pool
                    .capability_server_name(&server)
                    .or_else(|| pool.client(&server).map(|_| server.clone()))
                    .and_then(|resolved| pool.clients.read().get(&resolved).cloned())
                    .and_then(|client| client.peer.clone())
                    .ok_or_else(|| "MCP task owner disconnected".to_owned())?;
                let mut params = CancelTaskParams::new(raw_id);
                params.meta = meta;
                let request = ClientRequest::CancelTaskRequest(CancelTaskRequest::new(params));
                let response = peer
                    .send_request_with_option(
                        request,
                        PeerRequestOptions::with_timeout(MCP_TASK_CANCEL_TIMEOUT),
                    )
                    .await
                    .map_err(|error| format!("tasks/cancel send failed: {error}"))?
                    .await_response()
                    .await
                    .map_err(|error| format!("tasks/cancel failed: {error}"))?;
                match response {
                    ServerResult::TaskAckResult(_) | ServerResult::EmptyResult(_) => Ok(()),
                    _ => Err("tasks/cancel returned an unexpected response".to_owned()),
                }
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>
        });
        let weak = Arc::downgrade(self);
        let owner_session = session_id.to_owned();
        let target_session = initiator_session_id.to_owned();
        let server_name = server.to_owned();
        let remote_task_id = raw_task_id.to_owned();
        let on_terminal = Arc::new(
            move |result: &BackgroundTaskResult,
                  delivery_id: peri_acp_types::messages::MessageId| {
                // `settle_external` 在调用本回调前已把 task_id 设为会话侧公共 id
                // （`mcp-...`，与回执/任务面板一致）。远端 id（`shell-...`）另行
                // 以 `remote_task_id` 投递，继续用于 `tasks/get` 等 owner 操作。
                let result = result.clone();
                let delivery = delivery.clone();
                let target_session = target_session.clone();
                let owner_session = owner_session.clone();
                let server_name = server_name.clone();
                let remote_task_id = remote_task_id.clone();
                let weak = weak.clone();
                Box::pin(async move {
                    let pool = weak
                        .upgrade()
                        .ok_or_else(|| "MCP pool unavailable".to_owned())?;
                    pool.deliver_task_reminder(
                        &target_session,
                        &owner_session,
                        &server_name,
                        &result,
                        kind,
                        delivery_id,
                        delivery.as_ref(),
                        &remote_task_id,
                    )
                    .await
                })
                    as std::pin::Pin<
                        Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'static>,
                    >
            },
        );
        // `server` 是任务面板身份（v5 下为 capability 名）；客户端仍按 wire
        // server（`peri`）查，否则单出口的能力任务会被判成 owner 缺失。
        let wire_server = self
            .capability_server_name(server)
            .unwrap_or_else(|| server.to_owned());
        let owner_identity = self
            .clients
            .read()
            .get(&wire_server)
            .map(|client| format!("mcp:{server}:{:?}", client.source))
            .ok_or_else(|| "MCP task owner unavailable".to_owned())?;
        // Monitor 的请求键是 monitor 端任务 ID；其他 MCP 任务保留 server 作用域。
        let owner = if self.is_monitor_server(server) {
            ExternalTaskOwner::monitor(raw_task_id)
        } else {
            ExternalTaskOwner::mcp(server, raw_task_id)
        };
        Ok((
            manager,
            ExternalTaskRegistration {
                session_id: session_id.to_owned(),
                initiator_session_id: Some(initiator_session_id.to_owned()),
                owner_identity,
                owner,
                kind,
                summary: summary.to_owned(),
                started_at: Some(started_at.to_owned()),
                cancel,
                on_terminal,
            },
        ))
    }
}
