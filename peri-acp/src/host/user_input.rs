//! User input control and session event wiring. Scheduling decisions remain in Agent.

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use peri_acp_types::event::{EventSink, ExecutorEvent};
use peri_acp_types::event_v2::{EventBus, EventBusConfig};
use peri_agent::session::user_input_mailbox::{
    UserInputAttemptOutcome, UserInputMailbox, UserInputRunTicket,
};

use super::{task_scope, AcpServerConfig, PromptLocks, SharedSessions};
use crate::session::event_sink::TransportEventSink;
use crate::transport::types::AcpError;
use crate::transport::AcpTransport;

#[derive(Clone)]
pub(crate) struct UserInputRun {
    pub(super) ticket: UserInputRunTicket,
    terminal_delivered: Arc<AtomicBool>,
}

impl UserInputRun {
    pub(super) fn new(ticket: UserInputRunTicket) -> Self {
        Self {
            ticket,
            terminal_delivered: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn mark_terminal_delivered(&self) {
        self.terminal_delivered.store(true, Ordering::Release);
    }
}

pub(super) struct InputAttemptGuard {
    mailbox: Arc<UserInputMailbox>,
    ticket: UserInputRunTicket,
    finished: bool,
}

impl InputAttemptGuard {
    pub(super) fn new(mailbox: Arc<UserInputMailbox>, ticket: UserInputRunTicket) -> Self {
        Self {
            mailbox,
            ticket,
            finished: false,
        }
    }

    /// 正常返回后标记终态已由本轮结算，Drop 兜底不得再改写并发事实。
    ///
    /// 只用于 `dispatch_prompt_turn_with_input` 已返回的路径：否则会撤回本轮期间
    /// 新 dispatch 的输入（`fail_reserved` 会把 `paused` 置真并清空发送选择）。
    pub(super) fn disarm(&mut self) {
        self.finished = true;
    }

    /// 仅当本 ticket 已不再持有 active 时解除 Drop 兜底，返回是否已结算。
    ///
    /// `run_prompt` 在 attach 失败时返回 `Ok(Value::Null)`，此时 active 仍属本
    /// ticket；无条件 disarm 会让预留的 `active` 永久残留，`reserve_run` 直到
    /// Stop 或重载前一直返回 None。
    pub(super) fn disarm_if_settled(&mut self) -> bool {
        if self.mailbox.is_active_ticket(&self.ticket) {
            return false;
        }
        self.finished = true;
        true
    }

    pub(super) async fn finish(&mut self, result: &crate::session::executor::PromptResult) {
        let outcome = if result.failure.is_some() || result.persistence_inconsistent {
            UserInputAttemptOutcome::Failed
        } else if result.ok {
            UserInputAttemptOutcome::Completed
        } else {
            UserInputAttemptOutcome::Interrupted
        };
        self.mailbox.finish_attempt(&self.ticket, outcome).await;
        self.finished = true;
    }
}

impl Drop for InputAttemptGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.mailbox.fail_reserved(&self.ticket);
        }
    }
}

pub(super) async fn publish_run_started(
    session_id: &str,
    mailbox: &UserInputMailbox,
    ticket: &UserInputRunTicket,
    notifications: &super::execution::ExecutionNotifications,
    cfg: &AcpServerConfig,
    transport: &Arc<dyn AcpTransport>,
) -> Result<(), AcpError> {
    let event = mailbox
        .run_started_event(ticket, notifications.attempt_id.clone())
        .ok_or_else(|| AcpError::new(-32800, "user input attempt superseded"))?;
    let mut subscriber = cfg.controller.subscribe();
    let (bus, handles) = EventBus::new(EventBusConfig::default());
    bus.emit_state(event);
    drop(bus);
    let controller = Arc::clone(&cfg.controller);
    let sid = session_id.to_string();
    crate::event::forward_eventbus(
        handles,
        move |source, event| {
            controller.publish_event(&sid, &source, event);
        },
        None,
    )
    .await;
    loop {
        match subscriber.try_recv() {
            Ok(Some(message)) if message.envelope.session_id == session_id => {
                if let Some(ExecutorEvent::UserInputRunStarted {
                    generation,
                    request_id,
                }) = message.event
                {
                    if request_id == ticket.id {
                        return TransportEventSink::new(
                            Arc::clone(transport),
                            cfg.session_manager.caps_registry(),
                        )
                        .push_user_input_started(
                            session_id,
                            &generation,
                            &request_id,
                            notifications.run_kind,
                        )
                        .await;
                    }
                }
            }
            Ok(Some(_)) => {}
            _ => return Err(AcpError::new(-32603, "user input start event unavailable")),
        }
    }
}

pub(super) async fn ensure_mailbox(
    session_id: &str,
    cfg: &AcpServerConfig,
    transport: &Arc<dyn AcpTransport>,
) -> Result<Arc<UserInputMailbox>, AcpError> {
    if let Some(mailbox) = cfg.session_manager.user_input_mailbox_for(session_id) {
        return Ok(mailbox);
    }
    let inbox = cfg
        .session_manager
        .session_inbox_for(session_id)
        .ok_or_else(|| AcpError::new(-32602, "session not found"))?;
    let mut session = cfg
        .session_manager
        .get_session_mut(session_id)
        .ok_or_else(|| AcpError::new(-32602, "session not found"))?;
    if let Some(mailbox) = &session.user_input_mailbox {
        return Ok(Arc::clone(mailbox));
    }
    let (bus, handles) = EventBus::new(EventBusConfig::default());
    let mailbox = UserInputMailbox::new(
        session_id.to_string(),
        inbox,
        Arc::new(move |event| {
            bus.emit_state(event);
        }),
    );
    let controller = Arc::downgrade(&cfg.controller);
    let sid = session_id.to_string();
    let forward_sid = sid.clone();
    let cancellation = session.user_input_events_cancel.clone();
    let shutdown = cfg.host_task_spawner.shutdown_token();
    let mut subscriber = cfg.controller.subscribe();
    let sink = TransportEventSink::new(Arc::clone(transport), cfg.session_manager.caps_registry());
    let forward = crate::event::forward_eventbus(
        handles,
        move |source, event| {
            if let Some(controller) = controller.upgrade() {
                controller.publish_event(&forward_sid, &source, event);
            }
        },
        None,
    );
    let generation = mailbox.generation().to_owned();
    let lag_mailbox = Arc::clone(&mailbox);
    cfg.host_task_spawner
        .spawn(
            task_scope::HostTaskOwnerKind::Session,
            task_scope::HostTaskKind::UserInputEvents,
            async move {
                let delivery = async move {
                    loop {
                        match subscriber.recv().await {
                            Ok(message) if message.envelope.session_id == sid => {
                                match message.event {
                                    Some(ExecutorEvent::UserInputQueueChanged(snapshot)) => {
                                        if snapshot.generation == generation {
                                            if let Err(error) = sink
                                                .push_event(
                                                    &sid,
                                                    &ExecutorEvent::UserInputQueueChanged(snapshot),
                                                    0,
                                                )
                                                .await
                                            {
                                                tracing::warn!(
                                                    error = %error,
                                                    "user input snapshot send failed"
                                                );
                                            }
                                        }
                                    }
                                    // 父轮结束后事件泵已退出；复用会话级订阅把子任务
                                    // 生命周期继续送到 TUI，避免任务面板永远停留在运行中。
                                    Some(event @ ExecutorEvent::Originated(_))
                                        if matches!(
                                            event.payload(),
                                            ExecutorEvent::SubagentStarted { .. }
                                                | ExecutorEvent::SubagentStopped { .. }
                                        ) =>
                                    {
                                        if let Err(error) = sink.push_event(&sid, &event, 0).await {
                                            tracing::warn!(
                                                error = %error,
                                                "child lifecycle event send failed"
                                            );
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            Ok(_) => {}
                            Err(peri_controller::SubscriptionError::Lagged(skipped)) => {
                                tracing::warn!(skipped, "user input queue subscription lagged");
                                // 广播落后会丢失快照；立即补发当前快照。Delivered 本身由
                                // 事件泵的交付日志补发，客户端不再从终态合成气泡。
                                let snapshot = lag_mailbox.snapshot().await;
                                if snapshot.generation == generation {
                                    if let Err(error) = sink
                                        .push_event(
                                            &sid,
                                            &ExecutorEvent::UserInputQueueChanged(snapshot),
                                            0,
                                        )
                                        .await
                                    {
                                        tracing::warn!(
                                            error = %error,
                                            "lagged user input snapshot send failed"
                                        );
                                    }
                                }
                            }
                            Err(peri_controller::SubscriptionError::Closed) => break,
                        }
                    }
                };
                tokio::select! {
                    _ = cancellation.cancelled() => {}
                    _ = shutdown.cancelled() => {}
                    _ = async { tokio::join!(forward, delivery); } => {}
                }
            },
        )
        .map_err(|_| AcpError::new(-32800, "session is closing"))?;
    session.user_input_mailbox = Some(Arc::clone(&mailbox));
    drop(session);
    // 会话加载/构造后从 MQ 恢复尚未移交的用户输入；不 promote、不发送。
    if let Err(error) = mailbox.hydrate().await {
        tracing::warn!(%error, "user input queue hydrate failed");
    }
    Ok(mailbox)
}

pub(super) fn schedule_mailbox(
    session_id: &str,
    sessions: &SharedSessions,
    prompt_locks: &PromptLocks,
    cfg: &Arc<AcpServerConfig>,
    transport: &Arc<dyn AcpTransport>,
    cont_tx: &Arc<
        tokio::sync::mpsc::UnboundedSender<crate::session::executor::ContinuationRequest>,
    >,
) {
    let Some(mailbox) = cfg.session_manager.user_input_mailbox_for(session_id) else {
        return;
    };
    let Some(ticket) = mailbox.reserve_run() else {
        return;
    };
    let failed_mailbox = Arc::clone(&mailbox);
    let failed_ticket = ticket.clone();
    let sid = session_id.to_string();
    let sessions = Arc::clone(sessions);
    let prompt_locks = Arc::clone(prompt_locks);
    let transport = Arc::clone(transport);
    let cont_tx = Arc::clone(cont_tx);
    let cfg = Arc::clone(cfg);
    let spawner = cfg.host_task_spawner.clone();
    let result = spawner.spawn(
        task_scope::HostTaskOwnerKind::Session,
        task_scope::HostTaskKind::ContinuationTurn,
        async move {
            let mut next_ticket = Some(ticket);
            while let Some(ticket) = next_ticket {
                // 覆盖等待 prompt lock 期间的任务丢弃；进入 Agent 后由本轮 guard 结算。
                let mut reserved_guard =
                    InputAttemptGuard::new(Arc::clone(&mailbox), ticket.clone());
                let run = UserInputRun::new(ticket.clone());
                let params = serde_json::json!({
                    "sessionId": sid,
                    "requestId": ticket.id,
                    "message": { "role": "user", "content": [] },
                });
                let result = super::prompt_dispatch::dispatch_prompt_turn_with_input(
                    params,
                    super::PromptOrigin::QueuedUser,
                    None,
                    &sessions,
                    &prompt_locks,
                    &transport,
                    &cfg,
                    &cont_tx,
                    Some(run.clone()),
                )
                .await;
                if let Err(error) = result {
                    mailbox.fail_reserved(&ticket);
                    if !run.terminal_delivered.load(Ordering::Acquire) {
                        TransportEventSink::new(Arc::clone(&transport), cfg.session_manager.caps_registry())
                            .with_pending_continuation(super::pending_continuation::PendingContinuationProbe::new(&sessions, &cfg))
                            .push_done(&sid, "error", Some(&ticket.id)).await;
                    }
                    tracing::warn!(session_id = %sid, code = error.code, "user input execution failed");
                    // 上面的显式 fail_reserved 已结算本 ticket 的 active。
                    reserved_guard.disarm();
                    next_ticket = mailbox.reserve_run();
                } else if reserved_guard.disarm_if_settled() {
                    // 终态已由内层 finish_attempt 结算：外层 Drop 只兜底
                    // “等锁期间/执行途中任务被丢弃”，不得再改写并发事实。
                    next_ticket = mailbox.reserve_run();
                } else {
                    // attach 未成功（`Ok(Value::Null)`）且 active 仍属本 ticket：
                    // 保留 Drop 兜底，由 fail_reserved 清理后再交给后续调度。
                    next_ticket = None;
                }
            }
        },
    );
    if result.is_err() {
        failed_mailbox.fail_reserved(&failed_ticket);
    }
}

pub(super) fn starts_execution(method: &str) -> bool {
    matches!(method, "session/input/enqueue" | "session/input/dispatch")
}
