use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::FutureExt;
use peri_acp_types::identity::AgentId;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::agent::async_tasks::{
    BackgroundAgentInbox, BackgroundAgentInboxGuard, BackgroundTask, BackgroundTaskStatus,
    BgCancelHandle, BgTaskKind, TaskManager,
};
use crate::agent::events::{AgentEventHandler, ExecutorEvent};

use crate::agent::LangfuseBridgeLike;
use crate::session::factory::{DeregisterRuntimeFn, RegisterRuntimeFn};

use crate::session::subagent::lifecycle::BgCleanupGuard;
use crate::session::subagent::lifecycle::BgStopEmitV2;

use crate::session::subagent::terminal_settlement::TerminalMqRoute;
use crate::session::subagent::types::{ChildRunOutcome, SubagentFailure};
#[cfg(test)]
use crate::session::subagent::types::{SubagentLifecycleStart, SubagentLifecycleStop};

use crate::session::subagent::v2_bridge::SubagentStopV2Input;
use crate::session::subagent::v2_bridge::V2SubagentContext;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::thread::{AgentStatus, ThreadId, WorkState};

pub(super) struct BackgroundStartGate {
    pub(super) alive: Arc<parking_lot::Mutex<bool>>,
    pub(super) confirmed: tokio::sync::oneshot::Receiver<Result<(), String>>,
}

impl BackgroundStartGate {
    pub(super) async fn wait(&mut self) -> Result<(), String> {
        (&mut self.confirmed)
            .await
            .map_err(|_| "background startup confirmation is unconfirmed".to_string())?
    }
}

impl Drop for BackgroundStartGate {
    fn drop(&mut self) {
        *self.alive.lock() = false;
    }
}

pub(super) fn confirm_background_start(
    startup_alive: &parking_lot::Mutex<bool>,
    registration: oneshot::Sender<Result<(), String>>,
    confirmed: oneshot::Sender<Result<(), String>>,
    accept_handoff: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    // 与 gate 的 Drop 串行化：不能先消费 claim，再发现后台接收方已退出。
    let alive = startup_alive.lock();
    if !*alive {
        return Err("background execution stopped before startup acceptance".into());
    }
    registration
        .send(Ok(()))
        .map_err(|_| "background execution stopped before startup acceptance".to_string())?;
    let result = accept_handoff();
    confirmed
        .send(result.clone())
        .map_err(|_| "background execution stopped before startup confirmation".to_string())?;
    result
}

// ─── 后台运行 ────────────────────────────────────────────────────────────────

/// 后台子 agent：tokio::spawn 包装运行 + TaskManager 注册（S3.1 gate）+ 收尾。
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) async fn spawn_background_subagent(
    task_id: String,
    child_thread_id: String,
    agent_name: String,
    prompt: String,
    #[cfg(test)] cwd: String,
    max_iterations: usize,
    bg_event_sender: Option<tokio::sync::mpsc::UnboundedSender<ExecutorEvent>>,
    task_manager: Option<Arc<TaskManager>>,
    on_bg_complete: Option<peri_acp_types::tasks::OnBgCompleteFn>,
    langfuse_bridge: Option<Arc<dyn LangfuseBridgeLike>>,
    session_resources: Option<Arc<dyn SessionResources>>,
    terminal_route: Option<TerminalMqRoute>,
    deregister_runtime: Option<DeregisterRuntimeFn>,
    #[cfg(test)] on_subagent_start: Option<SubagentLifecycleStart>,
    #[cfg(test)] on_subagent_stop: Option<SubagentLifecycleStop>,
    register_runtime: Option<RegisterRuntimeFn>,
    parent_agent_id: Option<AgentId>,
    parent_tool_call_id: Option<String>,
    cancel_token: CancellationToken,
    v2_ctx: V2SubagentContext,
    parent_inbox: Option<peri_acp_types::session::InboxHandle>,
    resume_claim: Option<&mut crate::session::subagent::factory::ResumeClaim>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let resuming = resume_claim.is_some();
    let task_manager =
        task_manager.ok_or("Background tasks not available: no task manager configured")?;
    let permit = v2_ctx
        .session
        .subagent_host()
        .and_then(|host| host.child_owner.clone())
        .map(|owner| owner.acquire(v2_ctx.context.session.turn.execution_binding()))
        .transpose()?;
    let permit_slot = Arc::new(parking_lot::Mutex::new(permit));
    let execution_permit = Arc::clone(&permit_slot);
    let task_manager_spawn = Arc::clone(&task_manager);
    let agent_inbox = BackgroundAgentInbox::new(
        child_thread_id.clone(),
        v2_ctx.session.queue().clone(),
        cancel_token.clone(),
    );
    let inbox_guard = BackgroundAgentInboxGuard(Arc::clone(&agent_inbox));

    let prompt_summary: String = prompt.chars().take(100).collect();

    // 注册与 claim 移交均确认后，后台任务才可以开始执行。
    let (reg_tx, reg_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
    // The registration receipt belongs to this execution, including its panic path.
    let registration_slot = Arc::new(parking_lot::Mutex::new(None));
    let execution_registration = Arc::clone(&registration_slot);
    let panic_registration = Arc::clone(&registration_slot);
    let (confirmed_tx, confirmed_rx) = tokio::sync::oneshot::channel();
    let startup_alive = Arc::new(parking_lot::Mutex::new(true));
    let startup_gate = BackgroundStartGate {
        alive: Arc::clone(&startup_alive),
        confirmed: confirmed_rx,
    };

    let task_id_for_task = task_id.clone();
    let child_thread_id_for_task = child_thread_id.clone();
    let agent_name_for_task = agent_name.clone();
    let prompt_summary_for_task = prompt_summary.clone();
    #[cfg(test)]
    let cwd_for_task = cwd.clone();
    let panic_task_id = task_id.clone();
    let panic_thread_id = child_thread_id.clone();
    let panic_agent_name = agent_name.clone();
    let panic_prompt_summary = prompt_summary.clone();
    let mut panic_on_complete = on_bg_complete.clone();
    let panic_manager = Arc::clone(&task_manager);
    let panic_resources = session_resources.clone();
    let panic_terminal_route = terminal_route.clone();
    let runtime_started = Arc::new(AtomicBool::new(false));
    let cleanup_runtime: Option<DeregisterRuntimeFn> = deregister_runtime.map(|deregister| {
        let runtime_started = runtime_started.clone();
        Arc::new(move |thread_id: &str| {
            if runtime_started.swap(false, Ordering::AcqRel) {
                deregister(thread_id);
            }
        }) as DeregisterRuntimeFn
    });
    let cleanup_guard = BgCleanupGuard {
        thread_id: child_thread_id.clone(),
        deregister: cleanup_runtime.clone(),
        stop: None,
    };

    // Construct before the future: dropping an unpolled task still withdraws
    // the original, provably unstarted registration.
    let unstarted_registration = UnstartedRegistrationGuard {
        manager: Arc::clone(&task_manager),
        ticket: Arc::clone(&registration_slot),
        armed: true,
    };
    // 后台任务 future 持有 `session_resources`；放行前的 Working 写入与失败恢复
    // 需要同一句柄，先克隆一份留在本函数。
    let work_state_resources = session_resources.clone();
    let reminder_cancel = cancel_token.clone();
    let (close_handoff, close_handoff_rx) = oneshot::channel();
    let execution = async move {
        let mut unstarted_registration = unstarted_registration;
        let mut cleanup_guard = cleanup_guard;
        let inbox_guard = inbox_guard;
        let mut permit = execution_permit.lock().take();
        // Drop 顺序先关闭启动门，再释放 permit；与确认路径共用同一锁。
        let mut startup_gate = startup_gate;
        // S3.1 门控：注册结果（失败时调用方已发 Err；sender 被 drop 同样返回）
        match reg_rx.await {
            Ok(Ok(())) => {}
            _ => {
                // 未开始执行：释放准入，不留下永久 unconfirmed 状态。
                if let Some(permit) = permit.take() {
                    permit.finish(Ok(()));
                }
                return;
            }
        }
        if let Err(error) = startup_gate.wait().await {
            if let Some(permit) = permit.take() {
                permit.finish(Err(error));
            }
            return;
        }

        let registration = execution_registration
            .lock()
            .clone()
            .expect("startup gate only opens after registration");
        if let Err(error) = task_manager_spawn.mark_execution_started(&registration) {
            if let Some(permit) = permit.take() {
                permit.finish(Err(error.to_string()));
            }
            return;
        }
        unstarted_registration.armed = false;
        // 执行已获准开跑：先提交续跑意图再进入 loop，进程若在此刻退出，下次进入仍
        // 能看出这个 child 需要继续。resume 已在放行前写过 Working（失败即拒绝启动），
        // 这里只给其余后台启动补写；辅助写失败不阻断执行。
        if !resuming {
            if let Some(resources) = session_resources.as_deref() {
                if let Err(error) = resources
                    .set_work_state(
                        &ThreadId::from(child_thread_id_for_task.clone()),
                        WorkState::Working,
                    )
                    .await
                {
                    tracing::warn!(
                        thread_id = %child_thread_id_for_task,
                        %error,
                        "subagent work state write failed"
                    );
                }
            }
        }
        let started_at = peri_time::monotonic_now();
        // 运行时长提醒：30m/1h 只入队 Info（不唤醒 loop）；1.5h/2h 升级为
        // Defer + Warning 唤醒主 agent，给它一个明确的时间预算信号。
        let _runtime_reminders = parent_inbox.map(|inbox| {
            crate::session::subagent::runtime_reminder::spawn_runtime_reminders(
                inbox,
                task_id_for_task.clone(),
                child_thread_id_for_task.clone(),
                agent_name_for_task.clone(),
                reminder_cancel,
            )
        });
        // context 将被 move 进 run_react_loop，attempt_id 提前提取（Start/Stop emit 用）
        let execution_turn = v2_ctx.context.session.turn.clone();
        let event_stream = peri_acp_types::event::ChildEventStream::new(
            child_thread_id_for_task.clone(),
            execution_turn.execution_binding(),
        );
        let context = v2_ctx.context;
        let session = v2_ctx.session;
        // Start/Stop emit 需要 event_bus（partial move 后仍可用）+ 统一身份键
        let event_bus_for_emit = v2_ctx.event_bus;
        let subagent_agent_id = v2_ctx.agent_id;

        // S3.2 同步收尾 guard：abort/panic 时 deregister_runtime + 补发
        // v2 SubagentStop（含 v1 协议化直发，与 SubagentStarted 配对）。
        // 必须在本段事件 emit 之前构造。
        cleanup_guard.stop = Some(BgStopEmitV2 {
            event_bus: Arc::downgrade(&event_bus_for_emit),
            turn: execution_turn.clone(),
            parent_agent_id,
            child_agent_id: subagent_agent_id,
            agent_name: agent_name_for_task.clone(),
            // v1 协议化直发目标（bg 泵；None = 无 bg 通道，仅 v2 补发）
            sender: bg_event_sender.clone(),
            event_stream: event_stream.clone(),
        });
        // v1 协议化发射目标（bg 泵）：BG pump 独立于主 pump，主 turn 结束后仍存活。
        // 构造提前到 Started 直发之前（start 借用、stop 直发 clone、forwarder move）。
        let bg_forwarder_handler: Option<Arc<dyn AgentEventHandler>> =
            bg_event_sender.clone().map(|tx| {
                Arc::new(crate::agent::events::FnEventHandler(
                    move |ev: ExecutorEvent| {
                        let _ = tx.send(ev);
                    },
                )) as Arc<dyn AgentEventHandler>
            });
        let bg_forwarder_handler = crate::agent::subagent_event_forwarder::with_child_event_origin(
            bg_forwarder_handler,
            event_stream,
        );
        let bg_stop_handler = bg_forwarder_handler.clone();

        #[cfg(test)]
        if let Some(on_start) = &on_subagent_start {
            on_start(
                &child_thread_id_for_task,
                &agent_name_for_task,
                &cwd_for_task,
            );
        }
        crate::session::subagent::emit_subagent_start_v2(
            &event_bus_for_emit,
            execution_turn.attempt_id().clone(),
            parent_agent_id,
            subagent_agent_id,
            &agent_name_for_task,
            true,
            parent_tool_call_id.clone(),
        );
        crate::session::subagent::v2_bridge::forward_subagent_start_v1(
            bg_forwarder_handler.as_ref(),
            crate::session::subagent::build_subagent_start_v2(
                execution_turn.attempt_id().clone(),
                parent_agent_id,
                subagent_agent_id,
                &agent_name_for_task,
                true,
                parent_tool_call_id,
            ),
        );
        // 启动 v2 事件转发器：消费 SubAgent EventBus 的事件，注入 source_agent_id
        // 后转发到 bg_event_sender（BG pump 独立于主 pump，主 turn 结束后仍存活）。
        // SubagentStart/Stop 不在此转发（发射侧已同步协议化直发，防双发——
        // 见 `forward_subagent_start_v1` / `forward_subagent_stop_v1`）。
        let forwarder_handle =
            crate::agent::subagent_event_forwarder::spawn_subagent_event_forwarder_for_completion(
                v2_ctx.event_handles,
                bg_forwarder_handler,
                langfuse_bridge.clone(),
                child_thread_id_for_task.clone(),
            );

        let (mut outcome, reply_text) = {
            let replies = super::util::ChildRunReplies::capture(&session.transcript().read());
            let outcome = crate::session::subagent::child_runner::run_child_until_terminal(
                context,
                max_iterations,
                &session,
            )
            .await;
            // Freeze the result while this execution still owns the child session.
            let text = replies.latest_text(&session.transcript().read());
            (outcome, text)
        };
        // 已提交的交接不能替代后续 history flush 的确认。
        let mut history_flush_failed = false;
        if let Err(error) =
            crate::session::subagent::lifecycle::flush_session_history(&session).await
        {
            history_flush_failed = true;
            outcome = match outcome {
                ChildRunOutcome::HandedOff { receipt } => ChildRunOutcome::Failed {
                    error,
                    residual: Some(receipt),
                },
                ChildRunOutcome::Failed {
                    error: original,
                    residual,
                } => {
                    tracing::error!(%error, %original, "background child history flush failed after execution failure");
                    ChildRunOutcome::Failed {
                        error: original,
                        residual,
                    }
                }
                ChildRunOutcome::HandoffFailed { cause, failure } => {
                    tracing::error!(
                        %error,
                        "background child history flush failed after unconfirmed handoff; retaining structured failure"
                    );
                    let mut failure = failure;
                    failure.flush_error = Some(error.to_string());
                    ChildRunOutcome::HandoffFailed { cause, failure }
                }
                _ => ChildRunOutcome::Failed {
                    error,
                    residual: None,
                },
            };
        }
        if let ChildRunOutcome::Failed { error, .. } = &outcome {
            if !execution_turn.cancel_token.is_cancelled()
                && !matches!(error, crate::error::AgentError::Interrupted)
            {
                tracing::error!(
                    session_id = %child_thread_id_for_task,
                    attempt_id = %execution_turn.attempt_id(),
                    agent_name = %agent_name_for_task,
                    category = error.category_name(),
                    error = %error.user_facing_message(),
                    causes = ?error.cause_chain(),
                    "background child execution failed"
                );
            }
        }
        let interrupted = matches!(outcome, ChildRunOutcome::Interrupted);
        let explicit_close = interrupted
            || session.config().cancel_token.is_cancelled()
            || session
                .subagent_host()
                .is_some_and(|host| host.close_state.is_closing());
        if explicit_close {
            if let Some(owner) = session
                .subagent_host()
                .and_then(|host| host.child_owner.clone())
            {
                if let Err(error) = owner.begin_close_from_execution() {
                    tracing::error!(thread_id = %child_thread_id_for_task, %error, "child close intent registration failed");
                    cleanup_guard.deregister = None;
                    cleanup_guard.disarm_stop();
                    if let Some(permit) = permit.take() {
                        permit.finish(Err(error));
                    }
                    return;
                }
                if let Err(error) =
                    super::close::wait_for_child_retries(&owner, &task_manager_spawn, close_handoff)
                        .await
                {
                    tracing::error!(thread_id = %child_thread_id_for_task, %error, "child terminal retries incomplete; delegation terminal withheld");
                    cleanup_guard.deregister = None;
                    cleanup_guard.disarm_stop();
                    if let Some(permit) = permit.take() {
                        permit.finish(Err(error));
                    }
                    return;
                }
            }
            if let Some(permit) = permit.take() {
                permit.finish(Ok(()));
            }
        }
        if let Err(error) =
            crate::session::subagent::close::settle_explicit_close(&session, interrupted).await
        {
            tracing::error!(thread_id = %child_thread_id_for_task, %error, "child close incomplete; delegation terminal withheld");
            cleanup_guard.deregister = None;
            cleanup_guard.disarm_stop();
            return;
        }
        // Stop accepting messages before any async terminal work or notifications.
        drop(inbox_guard);

        // Successful settlement and cooperative cancellation publish the terminal
        // result; handoff/failure paths report through the delivery callback only.
        let mut publish_completed = matches!(
            &outcome,
            ChildRunOutcome::Settled | ChildRunOutcome::Interrupted
        );
        let mut drain_failure: Option<String> = None;
        // SubagentStop.result 是完整子 agent 输出，不做长度截断；显示层使用
        // 各自的有界预览并在裁剪时标记省略。
        let (text, mut output_summary, mut status, success, failure) = match &outcome {
            ChildRunOutcome::Settled => {
                let summary = reply_text.clone();
                (reply_text, summary, AgentStatus::Done, true, None)
            }
            ChildRunOutcome::Interrupted => (
                "Background sub-agent was interrupted".to_string(),
                "interrupted".to_string(),
                AgentStatus::Cancelled,
                false,
                None,
            ),
            ChildRunOutcome::HandedOff { receipt } => {
                let failure = SubagentFailure::handed_off(
                    &child_thread_id_for_task,
                    &agent_name_for_task,
                    receipt.clone(),
                );
                (
                    reply_text,
                    "delegation incomplete: pending tasks handed off".to_string(),
                    AgentStatus::Error,
                    false,
                    failure.safe_failure(),
                )
            }
            ChildRunOutcome::Failed { error, residual } => {
                let failure =
                    SubagentFailure::safe_failure_from_error(&child_thread_id_for_task, error);
                let mut output = format!(
                    "Background sub-agent failed: {}",
                    error.user_facing_message()
                );
                if let Some(receipt) = residual {
                    output.push_str("\n\n");
                    output.push_str(&crate::session::subagent::util::format_handoff_notice(
                        receipt,
                    ));
                }
                let summary = output.clone();
                (output, summary, AgentStatus::Error, false, failure)
            }
            ChildRunOutcome::HandoffFailed { cause, failure } => {
                let mut output = String::new();
                if let Some(cause) = cause {
                    output.push_str(&cause.user_facing_message());
                    output.push_str("\n\n");
                }
                output.push_str(&format!(
                    "{}: {}",
                    crate::session::subagent::types::handoff_failure_label(failure),
                    failure.error
                ));
                if let Some(flush) = &failure.flush_error {
                    output.push_str(&format!("\nhandoff history flush failed: {flush}"));
                }
                if let Some(receipt) = &failure.receipt {
                    output.push_str("\n\n");
                    output.push_str(&crate::session::subagent::util::format_handoff_notice(
                        receipt,
                    ));
                }
                let safe = match cause {
                    Some(cause) => {
                        SubagentFailure::safe_failure_from_error(&child_thread_id_for_task, cause)
                    }
                    None => {
                        let error =
                            crate::session::subagent::types::handoff_failure_agent_error(failure);
                        SubagentFailure::safe_failure_from_error(&child_thread_id_for_task, &error)
                    }
                };
                let summary = output.clone();
                (output, summary, AgentStatus::Error, false, safe)
            }
        };
        let output = match &outcome {
            ChildRunOutcome::HandedOff { receipt } => {
                format!(
                    "{text}\n\n{}",
                    crate::session::subagent::util::format_handoff_notice(receipt)
                )
            }
            _ => text,
        };
        let mut result = crate::agent::events::BackgroundTaskResult {
            task_id: task_id_for_task.clone(),
            agent_name: agent_name_for_task.clone(),
            prompt_summary: prompt_summary_for_task.clone(),
            success,
            output,
            tool_calls_count: crate::session::subagent::util::count_tool_calls_from_session(
                &session,
            ),
            duration_ms: started_at.elapsed().as_millis() as u64,
            child_thread_id: Some(child_thread_id_for_task.clone()),
            timed_out: false,
            subagent_failure: failure.clone(),
            shell_output: None,
        };
        let subagent_attempt_id = execution_turn.attempt_id();
        crate::session::subagent::emit_subagent_stop_v2_with_failure(
            &event_bus_for_emit,
            SubagentStopV2Input {
                attempt_id: subagent_attempt_id.clone(),
                parent_agent_id,
                child_agent_id: subagent_agent_id,
                agent_name: &agent_name_for_task,
                result: &output_summary,
                is_error: !result.success,
                subagent_failure: result.subagent_failure.clone(),
            },
        );
        // The guard retains only a Weak producer and stays armed throughout
        // drain, so forced abort still pairs Started with exactly one Stopped.
        if let Err(error) = crate::session::subagent::lifecycle::drain_subagent_events(
            event_bus_for_emit,
            forwarder_handle,
            langfuse_bridge,
        )
        .await
        {
            tracing::error!(thread_id = %child_thread_id_for_task, error = %error.user_facing_message(), causes = ?error.cause_chain(), "child event forwarding barrier incomplete");
            drain_failure = Some(error.to_string());
            if result.success {
                let failure =
                    SubagentFailure::new(&child_thread_id_for_task, &agent_name_for_task, error);
                result.output =
                    format!("Background sub-agent failed: {}", failure.public_message());
                output_summary = result.output.clone();
                result.subagent_failure = failure.safe_failure();
                result.success = false;
                publish_completed = false;
                status = AgentStatus::Error;
            } else {
                result.output = format!(
                    "{}\n\nchild event drain failed: {}",
                    result.output,
                    error.user_facing_message()
                );
                output_summary = result.output.clone();
            }
        }
        #[cfg(test)]
        if let Some(ref on_stop) = on_subagent_stop {
            on_stop(
                &child_thread_id_for_task,
                &agent_name_for_task,
                &cwd_for_task,
                &output_summary,
                !result.success,
            );
        }
        let mut on_bg_complete = on_bg_complete;
        let terminal_persisted = persist_background_terminal(
            session_resources.as_deref(),
            &child_thread_id_for_task,
            status,
            &mut result,
            terminal_route.as_ref(),
            &mut on_bg_complete,
        )
        .await;
        if !terminal_persisted {
            publish_completed = false;
            output_summary = if terminal_route.is_some() && on_bg_complete.is_some() {
                "Subagent terminal delivery pending".into()
            } else {
                result.output.clone()
            };
        }
        crate::session::subagent::v2_bridge::forward_subagent_stop_v1(
            bg_stop_handler.as_ref(),
            crate::session::subagent::build_subagent_stop_v2_with_failure(
                subagent_attempt_id.clone(),
                parent_agent_id,
                subagent_agent_id,
                &agent_name_for_task,
                &output_summary,
                !result.success,
                result.subagent_failure.clone(),
            ),
        );
        cleanup_guard.disarm_stop();

        // Preserve the error-path protocol: Stopped is the last wire event,
        // while the typed result still reaches the shared completion callback.
        if publish_completed {
            if let Some(ref sender) = bg_event_sender {
                let _ = sender.send(ExecutorEvent::BackgroundTaskCompleted(result.clone()));
            } else {
                tracing::warn!(
                    task_id = %task_id_for_task,
                    "bg_event_sender unavailable, BackgroundTaskCompleted event dropped"
                );
            }
        }
        // 先登记回执再交给补投器，避免补投成功早于原执行收尾而丢失确认。
        let pending_terminal = if !terminal_persisted && terminal_route.is_some() {
            let receipt = on_bg_complete
                .as_mut()
                .map(super::resource_owner::TerminalRetry::track);
            if let (Some(_), Some(permit)) = (&receipt, &permit) {
                permit.mark_terminal_retry();
            }
            receipt
        } else {
            None
        };
        settle_background_terminal(&task_manager_spawn, &registration, result, on_bg_complete)
            .await;
        let owner = session
            .subagent_host()
            .and_then(|host| host.child_owner.clone());
        // residual 是已确认的交接；无 receipt 时仍须检查动态到达的义务。
        let unsettled_obligations = match owner.as_ref() {
            Some(owner) => owner.has_unsettled_obligations().await,
            None => false,
        };
        let permit_result = if !terminal_persisted && pending_terminal.is_none() {
            Err("terminal_status_persist_failed".to_string())
        } else if let Some(error) = drain_failure.as_ref() {
            Err(format!("child event drain failed: {error}"))
        } else if history_flush_failed {
            Err("child history flush is unconfirmed".to_string())
        } else if matches!(outcome, ChildRunOutcome::HandoffFailed { .. }) {
            Err("child handoff persistence is unconfirmed".to_string())
        } else if matches!(outcome, ChildRunOutcome::Failed { residual: None, .. })
            && unsettled_obligations
        {
            Err("child settlement is unconfirmed after execution failure".to_string())
        } else {
            Ok(())
        };
        let parked_inbox = permit_result.is_ok() && !explicit_close;
        // 先注销再释放执行准入，避免 resume 重新注册后被本次停驻覆盖。
        if parked_inbox {
            crate::session::subagent::lifecycle::park_child_inbox(
                &session,
                &child_thread_id_for_task,
                &outcome,
            );
        }
        if let Some(permit) = permit {
            match (pending_terminal, permit_result) {
                (Some(receipt), Ok(())) => {
                    // 迟到的注销不能覆盖补投成功后立即 resume 的新运行。
                    drop(cleanup_guard);
                    receipt.lock().finish_after_delivery(permit);
                }
                (_, result) => permit.finish(result),
            }
        }
        // deregister 由 cleanup_guard drop 统一执行（正常/abort/panic 三路）
    };
    let join_handle = match super::close::spawn_with_close_handoff(
        &task_manager,
        Box::pin(async move {
            let started_at = peri_time::monotonic_now();
            if let Err(payload) = AssertUnwindSafe(execution).catch_unwind().await {
                let diagnostic = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic payload");
                tracing::error!(
                    task_id = %panic_task_id,
                    thread_id = %panic_thread_id,
                    panic = %diagnostic,
                    "background subagent execution panicked"
                );
                let mut result = crate::agent::events::BackgroundTaskResult {
                    task_id: panic_task_id.clone(),
                    agent_name: panic_agent_name,
                    prompt_summary: panic_prompt_summary,
                    success: false,
                    output: format!("Background sub-agent execution panicked: {diagnostic}"),
                    tool_calls_count: 0,
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    child_thread_id: Some(panic_thread_id.clone()),
                    timed_out: false,
                    subagent_failure: None,
                    shell_output: None,
                };
                persist_background_terminal(
                    panic_resources.as_deref(),
                    &panic_thread_id,
                    AgentStatus::Error,
                    &mut result,
                    panic_terminal_route.as_ref(),
                    &mut panic_on_complete,
                )
                .await;
                let registration = panic_registration.lock().clone();
                if let Some(registration) = registration {
                    settle_background_terminal(
                        &panic_manager,
                        &registration,
                        result,
                        panic_on_complete,
                    )
                    .await;
                }
            }
            // panic 已在边界内收敛；正常返回让 spawn_owned 确认执行已停止。
        }),
        close_handoff_rx,
    ) {
        Ok(handle) => handle,
        Err(error) => {
            if let Some(permit) = permit_slot.lock().take() {
                permit.finish(Ok(()));
            }
            return Err(error.into());
        }
    };

    // 注册到 BackgroundTaskRegistry
    let bg_task = BackgroundTask {
        id: task_id.clone(),
        agent_name: agent_name.clone(),
        prompt_summary,
        status: BackgroundTaskStatus::Running,
        started_at: peri_time::monotonic_now(),
        chrono_started_at: peri_time::now_wall().into(),
        kind: BgTaskKind::Agent,
        cancel_handle: BgCancelHandle::Abort(join_handle),
        cancel_token: Some(cancel_token.clone()),
        pid: None,
        output_preview: None,
        agent_inbox: Some(agent_inbox),
        // 本地 Agent owner 任务：投递归属是父会话，但该身份不在本函数作用域内，
        // 记录为 None（MCP 外部任务的投递归属在 tool dispatch 侧记录）。
        initiator_session_id: None,
        owner_session_id: None,
        owner_identity: None,
    };
    let ticket = match task_manager.register_pending_start(bg_task) {
        Ok(ticket) => ticket,
        Err(e) => {
            // S3.1：注册失败（Agent 类无并发上限，失败仅剩 session execution scope
            // 关闭一类）——通知包装任务直接 return（不执行 run_react_loop、不 emit
            // 任何事件），再如实返回错误。任务零事件零注册，无幽灵执行 / 无泄漏。
            let _ = reg_tx.send(Err(e.to_string()));
            return Err(format!("Failed to register background task: {}", e).into());
        }
    };
    *registration_slot.lock() = Some(ticket.clone());
    let mut registration = PendingBackgroundRegistration {
        manager: task_manager.clone(),
        ticket: Some(ticket),
        runtime_cleanup: cleanup_runtime.map(|cleanup| (child_thread_id.clone(), cleanup)),
    };
    let handoff = match resume_claim {
        Some(claim) => Some(claim.release().await?),
        None => None,
    };
    // 显式 resume 的认领只写 Active，不会解除之前的 Stopped。Working 必须在本函数
    // 报告成功前落库：否则进程在 worker 补写前退出会留下 Active + Stopped，冷恢复
    // 按设计跳过它，已接纳的 prompt 不再推进。写失败时 drop handoff 让认领 worker
    // 按未接收补偿回原状态，后台任务也不放行。
    if resuming {
        let resources = work_state_resources
            .as_deref()
            .ok_or("resume background start requires session resources")?;
        if let Err(error) = resources
            .set_work_state(&ThreadId::from(child_thread_id.clone()), WorkState::Working)
            .await
        {
            tracing::error!(
                thread_id = %child_thread_id,
                %error,
                "resume work state write failed; background start rejected"
            );
            return Err(format!("resume work state write failed: {error}").into());
        }
    }
    // 注册成功：先注册运行时（active_agents，与任务内 guard 的 deregister 配对），
    // 再放行包装任务继续执行。
    runtime_started.store(true, Ordering::Release);
    if let Some(register) = &register_runtime {
        register(child_thread_id.clone(), cancel_token, "independent".into());
    }
    let confirmation =
        confirm_background_start(&startup_alive, reg_tx, confirmed_tx, || match handoff {
            Some(handoff) => handoff.accept(),
            None => Ok(()),
        });
    if let Err(error) = confirmation {
        // 补偿只有认领 handle 一个所有者：drop handoff 后 worker 在同一门禁内
        // 恢复状态与工作意图；这里再写一次会与新任务竞争并可能覆盖其 Working。
        return Err(error.into());
    }
    registration.ticket = None;
    registration.runtime_cleanup = None;

    Ok(())
}

async fn persist_background_terminal(
    store: Option<&dyn SessionResources>,
    thread_id: &str,
    status: AgentStatus,
    result: &mut crate::agent::events::BackgroundTaskResult,
    terminal_route: Option<&TerminalMqRoute>,
    delivery: &mut Option<peri_acp_types::tasks::OnBgCompleteFn>,
) -> bool {
    // 有投递路由时，终态、续跑意图与结果消息由存储一次提交：三条事实不能分两次写，
    // 否则中断会留下「子任务已结束、父会话没收到结果」。
    if let Some(route) = terminal_route {
        let child = thread_id.to_owned();
        let message = super::terminal_settlement::settlement_message(result);
        if let Some(notify) = delivery.take() {
            *delivery = Some(super::terminal_settlement::atomic_result_notification(
                notify,
                result.success,
            ));
        }
        if let Err(error) = route.settle_message(&child, status, &message).await {
            tracing::error!(%thread_id, %error, "subagent terminal status write failed");
            *delivery = route.pending_delivery(child, status, message, &error, delivery.take());
            if delivery.is_none() {
                result.success = false;
                result.output = format!("subagent terminal status write failed: {error}");
            }
            return false;
        }
        return true;
    }
    let Some(store) = store else {
        // 没有存储就无法把终态与工作意图一次提交；不写半状态，按未结算失败返回，
        // 让父会话看到「结算未完成」而不是伪装成功。
        tracing::error!(
            %thread_id,
            "subagent terminal status write failed: session resources unavailable"
        );
        result.success = false;
        result.output = format!(
            "{}; subagent terminal status write failed: session resources unavailable",
            result.output
        );
        return false;
    };
    if let Err(error) =
        crate::session::subagent::terminal_settlement::settle_terminal_without_result(
            store,
            &ThreadId::from(thread_id),
            status,
        )
        .await
    {
        tracing::error!(%thread_id, %error, "subagent terminal status write failed");
        result.success = false;
        result.output = format!(
            "{}; subagent terminal status write failed: {error}",
            result.output
        );
        return false;
    }
    true
}

async fn settle_background_terminal(
    manager: &Arc<TaskManager>,
    registration: &peri_acp_types::tasks::TaskRegistrationTicket,
    result: crate::agent::events::BackgroundTaskResult,
    delivery: Option<peri_acp_types::tasks::OnBgCompleteFn>,
) {
    let task_id = result.task_id.clone();
    if let Some(delivery) = delivery {
        if let Err(error) = manager
            .settle_completed_awaited(registration, result, delivery)
            .await
        {
            tracing::error!(%task_id, %error, "subagent terminal delivery is pending");
        }
    } else {
        manager.complete(registration, result);
    }
}

fn withdraw_unstarted(
    manager: &TaskManager,
    ticket: Option<&peri_acp_types::tasks::TaskRegistrationTicket>,
) {
    if let Some(ticket) = ticket {
        if let Err(error) = manager.withdraw_unstarted_registration(ticket) {
            tracing::error!(task_id = %ticket.task_id(), %error, "background startup receipt withdrawal failed");
        }
    }
}

struct UnstartedRegistrationGuard {
    manager: Arc<TaskManager>,
    ticket: Arc<parking_lot::Mutex<Option<peri_acp_types::tasks::TaskRegistrationTicket>>>,
    armed: bool,
}

impl Drop for UnstartedRegistrationGuard {
    fn drop(&mut self) {
        if self.armed {
            withdraw_unstarted(&self.manager, self.ticket.lock().as_ref());
        }
    }
}

struct PendingBackgroundRegistration {
    manager: Arc<TaskManager>,
    ticket: Option<peri_acp_types::tasks::TaskRegistrationTicket>,
    runtime_cleanup: Option<(String, DeregisterRuntimeFn)>,
}

impl Drop for PendingBackgroundRegistration {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            if let Err(error) = self.manager.cancel(ticket.task_id()) {
                tracing::error!(task_id = %ticket.task_id(), %error, "background preparation cancellation failed");
            }
            withdraw_unstarted(&self.manager, Some(&ticket));
        }
        if let Some((thread_id, cleanup)) = self.runtime_cleanup.take() {
            cleanup(&thread_id);
        }
    }
}

#[cfg(test)]
#[path = "background_registration_test.rs"]
mod registration_tests;

#[cfg(test)]
#[path = "background_terminal_test.rs"]
mod terminal_tests;
