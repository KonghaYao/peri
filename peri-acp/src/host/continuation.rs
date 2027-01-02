//! MQ 监听和恢复协调共用调度入口。请求只是重查提示，调度权来自当前 MQ。
//! 取得 prompt lock 后还要复核会话代次，避免已消费的消息触发空跑。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use crate::session::executor::ContinuationRequest;
use peri_acp_types::cron;
use peri_acp_types::cron::CronContinuationRequest;
use peri_acp_types::cron::CronTrigger;
use peri_acp_types::cron::CronTriggerReminderError;
use peri_acp_types::session::{MessageKind, MessageQueue, MessageSource, QueuedMessage};
use peri_acp_types::system_reminder::{
    ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
    ReminderSource, SystemReminder, TrustedSystemReminder, TrustedSystemReminderFactory,
    SYSTEM_REMINDER_VERSION,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::task_scope::HostTaskKind;
use super::task_scope::HostTaskOwnerKind;
use super::task_scope::HostTaskSpawner;
use super::AcpServerConfig;
use super::PromptLocks;
use super::SessionState;
use super::SharedSessions;

pub(crate) fn take_continuation_for_request(
    state: &SessionState,
    req: &ContinuationRequest,
) -> Option<u64> {
    (state.session_id == req.session_id
        && !state.closing
        && state.close_in_flight == 0
        && !state.continuation_in_flight)
        .then_some(state.continuation_epoch)
}

pub(crate) fn continuation_still_valid(state: &SessionState, epoch: u64) -> bool {
    state.continuation_epoch == epoch
}

pub(crate) struct CronContinuationContext {
    pub(crate) sessions: SharedSessions,
    pub(crate) prompt_locks: PromptLocks,
    pub(crate) cfg: Arc<AcpServerConfig>,
    pub(crate) transport: Arc<dyn crate::transport::AcpTransport>,
    pub(crate) cont_tx: Arc<mpsc::UnboundedSender<ContinuationRequest>>,
    pub(crate) task_spawner: HostTaskSpawner,
    pub(crate) shutdown: CancellationToken,
}

pub(crate) async fn run_cron_continuation_scheduler(
    mut rx: mpsc::UnboundedReceiver<CronContinuationRequest>,
    context: CronContinuationContext,
) {
    let CronContinuationContext {
        sessions,
        prompt_locks,
        cfg,
        transport,
        cont_tx,
        task_spawner,
        shutdown,
    } = context;
    while let Some(req) = recv_until_shutdown(&mut rx, &shutdown).await {
        let sessions = sessions.clone();
        let locks = prompt_locks.clone();
        let cfg = Arc::clone(&cfg);
        let transport = Arc::clone(&transport);
        let cont_tx = Arc::clone(&cont_tx);
        let spawn_session = req.session_id.clone();
        let admitted = task_spawner.spawn(
            HostTaskOwnerKind::Session,
            HostTaskKind::ContinuationTurn,
            async move {
                let environment = sessions.lock().await.get(&req.session_id).and_then(|state| state.environment.clone());
                let deployment = environment.as_ref().map(|env| &env.cfg).unwrap_or(&cfg);
                match super::execution::approve_schedule(&req, &sessions, &locks, deployment, &transport).await {
                    Ok(true) => {}
                    Ok(false) => {
                        info!(session_id = %req.session_id, task_id = %req.trigger.task_id, "cron trigger rejected or cancelled");
                        return;
                    }
                    Err(error) => {
                        tracing::error!(session_id = %req.session_id, code = error.code, error = %error.message, "cron approval failed");
                        return;
                    }
                }
                let epoch = {
                    let mut sessions = sessions.lock().await;
                    let Some(state) = sessions.get_mut(&req.session_id) else { return };
                    let Some(current_inbox) = deployment.session_manager.v2_queue_for(&req.session_id) else { return };
                    if !current_inbox.subscribe_wake().same_channel(&req.inbox.subscribe_wake()) { return; }
                    if state.closing {
                        return;
                    }
                    // M13：本次触发必须可观察地被接纳或拒绝，不得静默丢触发。
                    // 拒绝即不执行任务指令——超长提示绝不截断后照常执行。
                    match enqueue_cron_trigger(&current_inbox, &req.trigger).await {
                        CronTriggerAdmission::Delivered => {}
                        CronTriggerAdmission::Rejected { reason } => {
                            warn!(
                                session_id = %req.session_id,
                                task_id = %req.trigger.task_id,
                                %reason,
                                "cron trigger rejected: task instruction was not executed"
                            );
                            return;
                        }
                    }
                    state.continuation_epoch
                };
                let result = super::dispatch_prompt_turn(
                    continuation_params(&req.session_id),
                    super::PromptOrigin::Scheduled,
                    Some(epoch),
                    &sessions,
                    &locks,
                    &transport,
                    &cfg,
                    cont_tx.as_ref(),
                )
                .await;
                if let Err(error) = result {
                    tracing::error!(session_id = %req.session_id, code = error.code, error = %error.message, "cron dispatch failed");
                }
                super::user_input::schedule_mailbox(
                    &req.session_id,
                    &sessions,
                    &locks,
                    &cfg,
                    &transport,
                    &cont_tx,
                );
            },
        );
        if let Err(error) = admitted {
            tracing::error!(session_id = %spawn_session, error = ?error, "cron task admission failed");
        }
    }
}

pub(crate) async fn scheduled_permission_mode(
    cfg: &AcpServerConfig,
    sessions: &SharedSessions,
    session_id: &str,
) -> Result<Arc<peri_acp_types::permission::SharedPermissionMode>, crate::transport::types::AcpError>
{
    let permission_mode = {
        let sessions = sessions.lock().await;
        let state = sessions
            .get(session_id)
            .ok_or_else(|| crate::transport::types::AcpError::new(-32602, "session not found"))?;
        if state.closing {
            return Err(crate::transport::types::AcpError::new(
                -32010,
                "Session is closing",
            ));
        }
        state
            .environment
            .as_ref()
            .map(|env| &env.cfg)
            .unwrap_or(cfg)
            .permission_mode
            .clone()
    };
    // 派发前的先行检查：只复核已记录证据。真正的准入复核在 dispatch_prompt_turn
    // 取得 prompt lock 之后（本次准入的权威检查）。
    super::workspace::reassert_expected(cfg, session_id, None).await?;
    Ok(permission_mode)
}

/// 一次 cron 触发的准入结果；调用方必须能观察到拒绝（不得静默丢触发）。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum CronTriggerAdmission {
    Delivered,
    Rejected { reason: String },
}

/// 把一次 cron 触发投递进会话队列。
///
/// - delivery_id 由 task + 本次 firing 身份派生：同一 firing 的重试/重复发布
///   只投递一次，新触发（新 firing_id）即使文案相同也各自投递一次。
/// - 超出可承载预算的历史任务不会 panic，也不会被静默截断后照常执行：
///   改为投递一条可观察的失败通知（Tui/Automation 受众，不唤醒模型推理），
///   失败证据随持久化投递保留。
pub(super) async fn enqueue_cron_trigger(
    queue: &MessageQueue,
    trigger: &CronTrigger,
) -> CronTriggerAdmission {
    match cron::cron_trigger_reminder(&trigger.task_id, &trigger.firing_id, &trigger.prompt) {
        Ok(reminder) => {
            let delivery_id =
                peri_acp_types::cron::cron_firing_delivery_id(&trigger.task_id, &trigger.firing_id);
            let message = QueuedMessage::system_reminder_with_delivery_id(
                MessageKind::Defer,
                MessageSource::CronTrigger,
                reminder,
                delivery_id,
            );
            match queue.enqueue(message).await {
                Ok(_) => CronTriggerAdmission::Delivered,
                Err(error) => CronTriggerAdmission::Rejected {
                    reason: error.to_string(),
                },
            }
        }
        Err(error) => {
            let notice = undeliverable_cron_reminder(trigger, &error);
            match notice {
                Some(notice) => {
                    let message = QueuedMessage::system_reminder(
                        MessageKind::Info,
                        MessageSource::CronTrigger,
                        notice,
                    );
                    if let Err(enqueue_error) = queue.enqueue(message).await {
                        warn!(
                            task_id = %trigger.task_id,
                            firing_id = %trigger.firing_id,
                            %enqueue_error,
                            "cron undeliverable notice enqueue failed"
                        );
                    }
                }
                None => warn!(
                    task_id = %trigger.task_id,
                    firing_id = %trigger.firing_id,
                    %error,
                    "cron trigger is undeliverable and its failure notice could not be built"
                ),
            }
            warn!(
                task_id = %trigger.task_id,
                firing_id = %trigger.firing_id,
                prompt_bytes = trigger.prompt.len(),
                %error,
                "cron trigger rejected: task instruction was not executed"
            );
            CronTriggerAdmission::Rejected {
                reason: error.to_string(),
            }
        }
    }
}

/// 可观察的投递失败通知：正文只含事件身份与限制摘要，不含原始（可能超长）指令。
fn undeliverable_cron_reminder(
    trigger: &CronTrigger,
    error: &CronTriggerReminderError,
) -> Option<TrustedSystemReminder> {
    TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Lifecycle,
            source: ReminderSource("cron".into()),
            kind: "trigger_undeliverable".into(),
            severity: ReminderSeverity::Warning,
            delivery: ReminderDelivery::Required,
            audiences: ReminderAudiences(vec![ReminderAudience::Tui, ReminderAudience::Automation]),
            body: format!(
                "Cron task {} could not be delivered and was not executed: {}",
                trigger.task_id, error
            ),
            summary: Some(format!("Cron task {} undeliverable", trigger.task_id)),
            metadata: serde_json::json!({
                "task_id": trigger.task_id,
                "firing_id": trigger.firing_id,
                "prompt_bytes": trigger.prompt.len(),
            }),
        })
        .ok()
}

/// 运行 per-session continuation scheduler（由 `run_acp_server` spawn）。
///
/// 循环消费 MQ 和显式恢复的通知；每次合格请求 spawn 一个
/// 续跑任务：获取该 session 的 prompt lock（与用户 prompt 同一把锁）→ 校验
/// 代际 → 以 `continuation=true` 走 [`dispatch_prompt_turn`]。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_continuation_scheduler(
    mut rx: mpsc::UnboundedReceiver<ContinuationRequest>,
    sessions: SharedSessions,
    prompt_locks: PromptLocks,
    cfg: Arc<AcpServerConfig>,
    transport: Arc<dyn crate::transport::AcpTransport>,
    cont_tx: std::sync::Weak<mpsc::UnboundedSender<ContinuationRequest>>,
    task_spawner: HostTaskSpawner,
    shutdown: CancellationToken,
) {
    struct SettleGuard {
        settling: Arc<Mutex<HashSet<String>>>,
        session_id: String,
    }
    impl Drop for SettleGuard {
        fn drop(&mut self) {
            if let Ok(mut settling) = self.settling.lock() {
                settling.remove(&self.session_id);
            }
        }
    }

    let cancel_settling: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    loop {
        let Some(req) = recv_until_shutdown(&mut rx, &shutdown).await else {
            break;
        };
        // 查询期间可能发生恢复早失败、Stop 或新输入。旧请求不能获得新代次。
        let (environment, observed_epoch) = {
            let sessions = sessions.lock().await;
            let Some(state) = sessions.get(&req.session_id).filter(|state| !state.closing) else {
                drop(sessions);
                allow_recovery_readmission(&cfg, &req);
                continue;
            };
            (state.environment.clone(), state.continuation_epoch)
        };
        let local = environment.as_ref().map(|env| &env.cfg).unwrap_or(&cfg);
        let cancellation = local
            .session_manager
            .get_session(&req.session_id)
            .and_then(|runtime| runtime.recovery_task_cancel())
            .filter(CancellationToken::is_cancelled);
        if let Some(cancel) = cancellation {
            // 取消结算无需等下属回报或消费 MQ，也不启动模型。
            let session_id = req.session_id;
            let inserted = cancel_settling
                .lock()
                .map(|mut settling| settling.insert(session_id.clone()))
                .unwrap_or(true);
            if !inserted {
                continue;
            }
            let settling = Arc::clone(&cancel_settling);
            let sessions = sessions.clone();
            let locks = prompt_locks.clone();
            let cfg = Arc::clone(&cfg);
            let spawn_session = session_id.clone();
            if let Err(error) = task_spawner.spawn(
                HostTaskOwnerKind::Session,
                HostTaskKind::ContinuationTurn,
                async move {
                    let local = environment.as_ref().map(|env| &env.cfg).unwrap_or(&cfg);
                    let _guard = SettleGuard {
                        settling,
                        session_id: session_id.clone(),
                    };
                    super::prompt_dispatch::settle_cancelled_recovery(
                        local,
                        &sessions,
                        &locks,
                        &session_id,
                        &cancel,
                    )
                    .await;
                },
            ) {
                if let Ok(mut settling) = cancel_settling.lock() {
                    settling.remove(&spawn_session);
                }
                tracing::warn!(?error, "recovered child cancellation admission failed");
            }
            continue;
        }
        let epoch = {
            let mut sessions = sessions.lock().await;
            match sessions.get_mut(&req.session_id) {
                Some(state) if !state.closing && state.continuation_epoch == observed_epoch => {
                    take_continuation_for_request(state, &req)
                }
                _ => None,
            }
        };
        let Some(epoch) = epoch else {
            allow_recovery_readmission(&cfg, &req);
            continue;
        };
        info!(
            session_id = %req.session_id,
            "continuation: scheduling AsyncContinuation"
        );

        let request = req.clone();
        let sessions2 = sessions.clone();
        let locks2 = prompt_locks.clone();
        let cfg2 = Arc::clone(&cfg);
        let transport2 = Arc::clone(&transport);
        let cont_tx2 = cont_tx.clone();
        let admitted = task_spawner.spawn(
            HostTaskOwnerKind::Session,
            HostTaskKind::ContinuationTurn,
            async move {
                let Some(cont_tx2) = cont_tx2.upgrade() else {
                    return;
                };
                // 子终态读取可能退避，不能卡住其他会话的调度。
                let local = environment.as_ref().map(|env| &env.cfg).unwrap_or(&cfg2);
                match super::recovery::waiting_for_child_results(local, &request.session_id).await {
                    Ok(true) => {
                        allow_recovery_readmission(local, &request);
                        return;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        // 查询失败不等于仍有下级回报；保留重查责任，由锁内资格决定本轮。
                        tracing::warn!(
                            session_id = %request.session_id,
                            %error,
                            "无法确认下级恢复结算；继续按锁内资格判定并请求重查"
                        );
                        if let Some(queue) = local.session_manager.v2_queue_for(&request.session_id) {
                            queue.request_recheck();
                        }
                    }
                }
                let session_id = request.session_id;
                // dispatch_prompt_turn 在获取同一把 prompt lock 后校验 epoch 和
                // MQ 身份，避免本处预先持锁后再次获取导致死锁。
                let params = continuation_params(&session_id);
                let result = super::dispatch_prompt_turn(
                    params,
                    super::PromptOrigin::Continuation {
                        recovery: request.recovery,
                    },
                    Some(epoch),
                    &sessions2,
                    &locks2,
                    &transport2,
                    &cfg2,
                    cont_tx2.as_ref(),
                )
                .await;
                if let Err(error) = result {
                    tracing::error!(session_id = %session_id, code = error.code, error = %error.message, "continuation dispatch failed");
                }
                super::user_input::schedule_mailbox(
                    &session_id,
                    &sessions2,
                    &locks2,
                    &cfg2,
                    &transport2,
                    &cont_tx2,
                );
            },
        );
        if let Err(error) = admitted {
            tracing::error!(session_id = %req.session_id, error = ?error, "continuation task admission failed");
            allow_recovery_readmission(&cfg, &req);
        }
    }
}

/// 恢复请求在 dispatch 前延期或失败，允许下次显式进入重新准入。
///
/// 只认 `recovery` 来源，普通 bg/steering 续跑的跳过不影响恢复准入。
fn allow_recovery_readmission(cfg: &AcpServerConfig, req: &ContinuationRequest) {
    if !req.recovery {
        return;
    }
    if let Some(runtime) = cfg.session_manager.get_session(&req.session_id) {
        runtime.allow_recovery_readmission();
    }
}

async fn recv_until_shutdown<T>(
    rx: &mut mpsc::UnboundedReceiver<T>,
    shutdown: &CancellationToken,
) -> Option<T> {
    tokio::select! {
        _ = shutdown.cancelled() => None,
        req = rx.recv() => req,
    }
}

/// 构造内部续跑请求参数：仅携带 sessionId + 空 message。
///
/// 空 content 在 `run_prompt` 中解析为空 `MessageContent`，配合
/// `continuation=true` 不写入空 human prompt、不触发 keepgoing 语义。
fn continuation_params(session_id: &str) -> Value {
    serde_json::json!({
        "sessionId": session_id,
        "message": { "role": "user", "content": [] },
    })
}

#[cfg(test)]
#[path = "continuation_test.rs"]
mod tests;
