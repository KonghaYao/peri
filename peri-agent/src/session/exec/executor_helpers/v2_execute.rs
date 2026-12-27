use super::loop_terminal;
#[cfg(test)]
pub(crate) use super::loop_terminal::classify_loop_terminal;
#[cfg(test)]
use super::loop_terminal::log_loop_terminal;
use crate::session::config::DEFAULT_AGENT_MAX_ITERATIONS;
use std::fmt::{self, Debug, Formatter};

use std::sync::Arc;

use peri_acp_types::command::PromptStopReason;

use peri_acp_types::event::AgentEventHandler;
use peri_acp_types::event::EventPublisher;
use peri_acp_types::event::ExecutorEvent;

use peri_acp_types::event_v2::EventHandles;
use peri_acp_types::frozen::ChildHandlerFactory;
use peri_acp_types::frozen::ThreadPersistence;
use peri_acp_types::goal::GoalController;
use peri_acp_types::identity::EventDeliveryClass;
use peri_acp_types::identity::SessionSeq;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::runtime::UnstampedEvent;
use peri_acp_types::session::ExecutionFailure;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::tasks::BgTaskKind;
use peri_acp_types::tasks::TaskManager;
use tokio_util::sync::CancellationToken;
use tracing::{error, warn};

use crate::agent::async_tasks::TaskManager as AgentTaskManager;
use crate::agent::react::AgentInput;

use crate::agent::stages::LoopResult;
use crate::agent::state::AgentState;
use crate::session::exec::executor::FrozenSessionData;
use crate::session::exec::stage_builder::{CachedLlmInstances, V2AgentOutput};
use crate::session::memory_probe;
use crate::session::user_input_mailbox::UserInputMailbox;
use crate::session::MessageTranscript;

use crate::session::exec::executor_helpers::ExecOutcome;

/// 发布 forwarder 收到的一条事件，并把交付事件的发布序号绑定到交付日志。
///
/// 交付事件经可靠 render FIFO 进入 forwarder，因此这里补打的序号就是交付在
/// 事件流中的真实位置；后续事件即使经订阅/队列丢失，泵也能按该序号在水位前
/// 补发。无 mailbox 或发布失败（`None`）时只发布、不绑定。
fn publish_forwarded_event(
    publisher: &dyn EventPublisher,
    session_id: &str,
    source: &UnstampedEvent,
    exec_ev: ExecutorEvent,
    mailbox: Option<&UserInputMailbox>,
) -> Option<SessionSeq> {
    let delivered_input = match &exec_ev {
        ExecutorEvent::UserInputDelivered { input_id, .. } => Some(input_id.clone()),
        _ => None,
    };
    let session_seq = publisher.publish_event(session_id, source, exec_ev);
    if let (Some(input_id), Some(session_seq), Some(mailbox)) =
        (delivered_input, session_seq, mailbox)
    {
        mailbox.bind_delivery_sequence(&input_id, session_seq);
    }
    session_seq
}

/// EventBus forwarder 启动器闭包（ACP 侧持有 Langfuse bridge 构造；
/// 参数 = event_handles / 主 agent_id / 事件消费闭包）。
pub type ForwarderLauncherFn = Arc<
    dyn Fn(
            EventHandles,
            String,
            Box<dyn Fn(UnstampedEvent, ExecutorEvent) + Send + Sync>,
        ) -> tokio::task::JoinHandle<()>
        + Send
        + Sync,
>;

// ── v2 stages 装配与 ReAct 循环驱动 ────────────────────────────────────────

/// stage 装配请求（注入 `StageBuildFn` 的输入；L5：自原
/// `build_and_execute_agent_v2` 的 stage 相关参数打包）。
///
/// `langfuse_tracer` 不进入本结构——stage 构建的 Langfuse bridge 由 ACP
/// 装配面闭包捕获（`StageBuildInput::langfuse_bridge_factory` 注入点）。
#[allow(clippy::type_complexity)]
pub struct StageBuildRequest {
    pub cached_llm: Option<CachedLlmInstances>,
    pub frozen_session: FrozenSessionData,
    pub event_handler: Arc<dyn AgentEventHandler>,
    pub agent_overrides: Option<peri_acp_types::agents::AgentOverrides>,
    pub preload_skills: Vec<String>,
    pub child_handler_factory: Option<ChildHandlerFactory>,
    pub auxiliary_model: Option<Arc<dyn peri_model::Model>>,
    pub thread_persistence: ThreadPersistence,
    pub goal_controller: Option<Arc<dyn GoalController>>,
    pub task_manager: Option<Arc<AgentTaskManager>>,
    pub on_bg_complete: Option<peri_acp_types::tasks::OnBgCompleteFn>,
}

/// stage 装配注入面（ACP 侧从 `SessionContext` 投影 `StageBuildInput` 并补齐
/// LLM 构造 / 渲染 / 观测注入后调用 stage 装配本体）。
pub type StageBuildFn = Arc<
    dyn Fn(
            StageBuildRequest,
        ) -> Result<
            (V2AgentOutput, Option<CachedLlmInstances>),
            crate::session::exec::stage_builder::StageBuildError,
        > + Send
        + Sync,
>;

/// v2 执行请求（L5：原 `build_and_execute_agent_v2` 22 参数对象化；
/// ACP 特有构造全部经注入面接入，本模块只消费契约化输入）。
#[allow(clippy::type_complexity)]
pub struct V2ExecuteRequest {
    // ── 会话数据 ──
    pub session_id: String,
    pub user_input_mailbox: Option<Arc<crate::session::user_input_mailbox::UserInputMailbox>>,
    /// 会话级后台结果处理责任 owner；None 时本次执行创建本地 owner。
    pub async_result_mailbox: Option<Arc<crate::session::async_result_mailbox::AsyncResultMailbox>>,
    pub cwd: String,
    pub cancel: CancellationToken,
    pub session_resources: Option<Arc<dyn SessionResources>>,
    pub thread_id: Option<String>,
    pub agent_input: AgentInput,
    /// 有效集合的持久化历史（同 `TurnInput::history_payloads`）：已排除正文不在此列。
    pub history_payloads: Vec<peri_acp_types::store::PersistedPayload>,
    pub cached_llm: Option<CachedLlmInstances>,
    pub task_manager: Option<Arc<dyn TaskManager>>,
    pub continuation: bool,
    // ── stage 装配输入（透传 StageBuildRequest）──
    pub frozen_session: FrozenSessionData,
    pub event_handler: Arc<dyn AgentEventHandler>,
    pub agent_overrides: Option<peri_acp_types::agents::AgentOverrides>,
    pub preload_skills: Vec<String>,
    pub child_handler_factory: Option<ChildHandlerFactory>,
    pub auxiliary_model: Option<Arc<dyn peri_model::Model>>,
    pub thread_persistence: ThreadPersistence,
    pub goal_controller: Option<Arc<dyn GoalController>>,
    pub on_bg_complete: Option<peri_acp_types::tasks::OnBgCompleteFn>,
    // ── 注入面（L5 依赖反转）──
    /// 事件发射端口（ACP/Controller 适配层；Phase 2/3/4/7/9 统一发射点）。
    pub publisher: Arc<dyn EventPublisher>,
    /// stage 装配注入面（ACP 侧投影 `StageBuildInput` + 补齐注入）。
    pub stage_build: StageBuildFn,
    /// LLM 缓存回写（ACP 侧 AgentPool；Phase 1 装配产物入池）。
    pub store_llm: Arc<dyn Fn(CachedLlmInstances) + Send + Sync>,
    /// cancel cascade 子 agent（ACP 侧 SessionManager；循环失败后触发）。
    pub cancel_cascade: Arc<dyn Fn(&str) + Send + Sync>,
    /// EventBus forwarder 启动器（ACP 侧持有 Langfuse bridge 构造）。
    pub forwarder_launcher: ForwarderLauncherFn,
    /// loop 结束后 MQ 仍有待消费消息时通知宿主 continuation scheduler。
    pub continuation_notify: Option<
        tokio::sync::mpsc::UnboundedSender<crate::session::exec::executor::ContinuationRequest>,
    >,
    /// 本轮插件指引文本（Host 依据会话元数据生成；随当前请求投递）。
    ///
    /// 以 Model-only canonical reminder 入队，不修改 frozen system prompt；
    /// 空表示本轮没有已选插件或没有可见 Loader。
    pub plugin_guidance: Vec<String>,
}

/// 通过注入的 stage 装配面构造 StageContext，再由 [`run_react_loop`](crate::agent::stages::run_react_loop) 驱动循环
/// （P5 后的单一执行路径）。
///
/// 关键设计：
/// - LLM/middleware 装配由 ACP 注入面完成（构造 `AgentComponents` → `StageContext`）
/// - 工具执行由 `stages/tool_dispatch` 完成（每轮从 `shared_tools` 取）
/// - 事件出口：v2 stages 通过 EventBus emit 三层事件（Render/State/Observe），
///   本函数经注入的 forwarder 启动器将其映射为 `ExecutorEvent` 并统一发射，
///   复用 event_tx / pump 管线
/// - 历史消息：seed 到 transcript；用户输入：作为 Prompt push 到 v2 queue
///
/// 调用前已完成副作用（register/deregister、event_handler、
/// workflow 消费者 spawn、goal_controller）。所有副作用与 v1 一致。
pub async fn build_and_execute_agent_v2(req: V2ExecuteRequest) -> ExecOutcome {
    use peri_acp_types::session::{MessageKind, MessageSource as V2MessageSource, QueuedMessage};

    // Restore the inherited boundary and compact state before spawning forwarders.
    // A failed/corrupt snapshot must not enter Reason with unclassified history.
    let restored_history = async {
        let Some((store, tid)) = req.session_resources.as_ref().zip(req.thread_id.as_ref()) else {
            return Ok::<_, anyhow::Error>((
                peri_acp_types::store::InheritedContext::default(),
                Default::default(),
            ));
        };
        let state = store.load_transcript_restore_state(tid).await?;
        Ok((state.inherited, state.own_flags))
    }
    .await;

    // Phase 1: build StageContext（内部消费 AgentComponents）
    let concrete_tm: Option<Arc<AgentTaskManager>> = req.task_manager.clone().and_then(|tm| {
        let tm_any: Arc<dyn std::any::Any + Send + Sync> =
            tm as Arc<dyn std::any::Any + Send + Sync>;
        tm_any.downcast::<AgentTaskManager>().ok()
    });
    let (mut v2_out, new_cache, inherited, own_flags) = match restored_history.and_then(
        |(inherited, own_flags)| {
            (req.stage_build)(StageBuildRequest {
                cached_llm: req.cached_llm,
                frozen_session: req.frozen_session,
                event_handler: req.event_handler,
                agent_overrides: req.agent_overrides,
                preload_skills: req.preload_skills,
                child_handler_factory: req.child_handler_factory,
                auxiliary_model: req.auxiliary_model,
                thread_persistence: req.thread_persistence,
                goal_controller: req.goal_controller,
                task_manager: concrete_tm,
                on_bg_complete: req.on_bg_complete,
            })
            .map(|(output, cache)| (output, cache, inherited, own_flags))
            .map_err(anyhow::Error::from)
        },
    ) {
        Ok(output) => output,
        Err(error) => {
            error!(session_id = %req.session_id, stage = "stage_build", error = %format_args!("{error:#}"), causes = ?error.chain().map(ToString::to_string).collect::<Vec<_>>(), "[v2] stage build failed");
            let failure =
                ExecutionFailure::internal(format!("Agent stage initialization failed: {error:#}"));
            let source = UnstampedEvent::new(
                String::new(),
                String::new(),
                None,
                EventDeliveryClass::Critical,
            );
            req.publisher.publish_event(
                &req.session_id,
                &source,
                ExecutorEvent::AgentExecutionFailed {
                    message: failure.public_message.clone(),
                },
            );
            return ExecOutcome {
                execution_binding: None,
                ok: false,
                stop_reason: PromptStopReason::EndTurn,
                failure: Some(failure),
                history_replaced_by_compaction: false,
                persisted_payloads: req.history_payloads,
                persistence_inconsistent: false,
                agent_state: AgentState::new(&req.cwd),
            };
        }
    };
    // 该标记只描述**本轮**是否提交过 Full；跨轮重置，避免一次 Full 后每个普通
    // append turn 都被 Host 当成新提交（并触发一次 bounds 读取）。
    v2_out
        .session
        .transcript()
        .write()
        .reset_full_compaction_committed();
    v2_out.context.session.user_input_mailbox = req.user_input_mailbox.clone();
    if let Some(mailbox) = &req.user_input_mailbox {
        v2_out.session.set_user_input_mailbox(mailbox.clone());
    }
    if let Some(mailbox) = &req.async_result_mailbox {
        v2_out.session.set_async_result_mailbox(Arc::clone(mailbox));
        v2_out.context.session.async_result_mailbox = Arc::clone(mailbox);
        // 显式用户继续（非自动 continuation，或队列交接的用户输入）恢复被 Stop
        // 暂停或被阶段失败阻塞的处理责任。
        let explicit_continue = !req.continuation
            || req
                .user_input_mailbox
                .as_ref()
                .is_some_and(|mailbox| mailbox.has_handed_off_inputs());
        if explicit_continue {
            mailbox.resume_scope();
        }
    }
    if let Some(cache) = new_cache {
        (req.store_llm)(cache);
    }

    // Phase 6: push 用户输入到 v2 queue（Receive 阶段消费）。
    // [ARC-KEEPGOING-001] 空 content 的**非 continuation** prompt 即 keepgoing
    // （空 Prompt 入队是唯一唤醒信号：Receive 消费计数 >0 才推进 Compact/Reason；
    // 缺省时 run_react_loop 在 Receive 退出判断处直接 Completed，表现为
    // 「继续」按钮一点就停且无模型调用）。空 human 不写入 transcript
    // （append_messages_to_transcript 跳过空 Prompt），也不产生空 user 气泡。
    // continuation（含队列交接路径）不 push——其输入经 mailbox handoff 入队。
    let input_ticket = req
        .user_input_mailbox
        .as_ref()
        .and_then(|mailbox| mailbox.active_run_ticket());
    if !req.continuation {
        if let Err(error) = v2_out
            .context
            .session
            .queue
            .enqueue_sent(QueuedMessage::prompt(
                V2MessageSource::UserInput,
                BaseMessage::human(req.agent_input.content.clone()),
            ))
            .await
        {
            // 初始指令没有进入 MQ：本轮不得继续跑并报告 Completed。
            error!(session_id = %req.session_id, %error, "initial prompt enqueue failed");
            let failure = ExecutionFailure::internal(format!(
                "Initial prompt could not be admitted to the thread MQ: {error}"
            ));
            let source = UnstampedEvent::new(
                v2_out.context.attempt_id().to_string(),
                String::new(),
                None,
                EventDeliveryClass::Critical,
            );
            req.publisher.publish_event(
                &req.session_id,
                &source,
                ExecutorEvent::AgentExecutionFailed {
                    message: failure.public_message.clone(),
                },
            );
            if let (Some(mailbox), Some(ticket)) = (&req.user_input_mailbox, &input_ticket) {
                mailbox.record_attempt_outcome(
                    ticket,
                    crate::session::user_input_mailbox::UserInputAttemptOutcome::Failed,
                );
            }
            return ExecOutcome {
                execution_binding: Some(v2_out.context.session.turn.execution_binding()),
                ok: false,
                stop_reason: PromptStopReason::EndTurn,
                failure: Some(failure),
                history_replaced_by_compaction: false,
                persisted_payloads: req.history_payloads,
                persistence_inconsistent: false,
                agent_state: AgentState::new(&req.cwd),
            };
        }
    }

    // 插件指引随当前请求投递：与用户 Prompt 同批进入 Receive，但不写入 frozen
    // system prompt，也不改写用户正文（Model-only canonical reminder）。
    // 逐段入队失败必须终止本轮：部分指引已落库时不能继续并报告成功。
    if !req.plugin_guidance.is_empty() {
        // 指引绑定本 attempt：行本身不唤醒新执行，后续执行会把遗留行按过期处理。
        let execution_binding = v2_out.context.session.turn.execution_binding();
        if let Err(failure) = crate::session::exec::executor::plugin_guidance::push_plugin_guidance(
            &v2_out.context.session.queue,
            &req.plugin_guidance,
            &execution_binding,
        )
        .await
        {
            let crate::session::exec::executor::plugin_guidance::GuidanceEnqueueFailure {
                error,
                cleanup,
                uncertain,
            } = failure;
            error!(session_id = %req.session_id, %error, "plugin guidance enqueue failed");
            if let Some(uncertain_id) = uncertain {
                // 写入结果未知：即使存储暂时查不到该行，也必须留下身份，便于诊断遗留指引。
                warn!(
                    session_id = %req.session_id,
                    message_id = ?uncertain_id,
                    "plugin guidance enqueue outcome is uncertain; attempting attempt-scoped cleanup"
                );
            }
            // 逐段入队失败时，前面已提交的指引片段与结果未知但已查回的片段必须随本次
            // attempt 一起清理，否则下一次 Receive 会把它当作完整指引消费。这里只允许
            // 删除 SystemInjected 行，用户输入仍由取消/重投递契约管理。
            if let Err(cleanup_error) = v2_out
                .context
                .session
                .queue
                .discard_system_injected_for_attempt(&cleanup, &execution_binding)
                .await
            {
                error!(
                    session_id = %req.session_id,
                    error = %cleanup_error,
                    ?uncertain,
                    "plugin guidance cleanup failed"
                );
            }
            let failure = ExecutionFailure::internal(format!(
                "Plugin guidance could not be admitted to the thread MQ: {error}"
            ));
            let source = UnstampedEvent::new(
                v2_out.context.attempt_id().to_string(),
                String::new(),
                None,
                EventDeliveryClass::Critical,
            );
            req.publisher.publish_event(
                &req.session_id,
                &source,
                ExecutorEvent::AgentExecutionFailed {
                    message: failure.public_message.clone(),
                },
            );
            if let (Some(mailbox), Some(ticket)) = (&req.user_input_mailbox, &input_ticket) {
                mailbox.record_attempt_outcome(
                    ticket,
                    crate::session::user_input_mailbox::UserInputAttemptOutcome::Failed,
                );
            }
            return ExecOutcome {
                execution_binding: Some(execution_binding),
                ok: false,
                stop_reason: PromptStopReason::EndTurn,
                failure: Some(failure),
                history_replaced_by_compaction: false,
                persisted_payloads: req.history_payloads,
                persistence_inconsistent: false,
                agent_state: AgentState::new(&req.cwd),
            };
        }
    }

    // Phase 2: bg event pump（复用 V2AgentOutput.bg_event_rx）
    // 后台子 Agent 可能晚于父执行结束；事件仍投到父会话，但身份必须来自子执行。
    {
        let mut bg_event_rx = v2_out.bg_event_rx;
        let publisher = Arc::clone(&req.publisher);
        let bg_session_id = req.session_id.clone();
        let bg_attempt_id = v2_out.context.attempt_id().to_string();
        let bg_agent_id = v2_out.context.session.agent_id.to_string();
        tokio::spawn(async move {
            let mut bg_event_count: u64 = 0;
            while let Some(bg_event) = bg_event_rx.recv().await {
                bg_event_count += 1;
                let origin = bg_event.child_origin();
                let source = UnstampedEvent::new(
                    origin.map_or_else(
                        || bg_attempt_id.clone(),
                        |o| o.execution.attempt_id.to_string(),
                    ),
                    origin.map_or_else(|| bg_agent_id.clone(), |o| o.child_thread_id.clone()),
                    None,
                    EventDeliveryClass::Critical,
                );
                publisher.publish_event(&bg_session_id, &source, bg_event);
            }
            tracing::debug!(
                total = bg_event_count,
                "bg-event-pump: all senders dropped, exiting"
            );
        });
    }

    // Phase 3: todo forwarder（同 v1，复用 V2AgentOutput.todo_rx）
    {
        let mut todo_rx = v2_out.todo_rx;
        let publisher = Arc::clone(&req.publisher);
        let sid = req.session_id.clone();
        let attempt_id = v2_out.context.attempt_id().to_string();
        tokio::spawn(async move {
            while let Some(todos) = todo_rx.recv().await {
                let entries: Vec<peri_acp_types::event::TodoEntry> = todos
                    .into_iter()
                    .map(|t| peri_acp_types::event::TodoEntry {
                        content: t.content,
                        active_form: t.active_form,
                        status: match t.status {
                            peri_acp_types::tools::TodoStatus::Pending => {
                                peri_acp_types::event::TodoStatus::Pending
                            }
                            peri_acp_types::tools::TodoStatus::InProgress => {
                                peri_acp_types::event::TodoStatus::InProgress
                            }
                            peri_acp_types::tools::TodoStatus::Completed => {
                                peri_acp_types::event::TodoStatus::Completed
                            }
                        },
                    })
                    .collect();
                // todo 更新是事件流的一部分，发射点统一经 EventPublisher
                let source = UnstampedEvent::new(
                    attempt_id.clone(),
                    String::new(),
                    None,
                    EventDeliveryClass::Critical,
                );
                publisher.publish_event(&sid, &source, ExecutorEvent::TodoUpdate(entries));
            }
        });
    }

    // Phase 4: EventBus forwarder（v2 → ExecutorEvent）
    // 通过 tokio::select! 同时排空 render / state / observe 三层通道，
    // 将 v2 事件经 mapper_v2 映射为 ExecutorEvent，经注入的 launcher 启动
    // 转发任务（biased select 顺序不变量单点保持在 ACP 侧 forwarder）。
    // 注意：不直接 push 到 event_sink —— spawn_event_pump 已订阅事件流并
    // 负责推送 sink（含 push_done 同步）。直推会造成 TUI 双重渲染。
    //
    // [TRAP] StepCommitted 在 render_tx 通道（与同迭代 TextChunk/ToolStarted/
    // ToolEnded 共享 FIFO），不能放回 state_tx：跨通道 biased select! 只保证
    // 单次迭代内的优先级，不保证跨迭代——iter2 的 TextChunk 会先于 iter1 的
    // StepCommitted 被消费，污染 partial，渲染出"新文本在旧工具之前"的错乱。
    let forwarder_handle = {
        let publisher = Arc::clone(&req.publisher);
        let sid = req.session_id.clone();
        let agent_id = v2_out.context.session.agent_id.to_string();
        let delivery_mailbox = req.user_input_mailbox.clone();
        (req.forwarder_launcher)(
            v2_out.event_handles,
            agent_id,
            Box::new(move |source, exec_ev| {
                publish_forwarded_event(
                    publisher.as_ref(),
                    &sid,
                    &source,
                    exec_ev,
                    delivery_mailbox.as_deref(),
                );
            }),
        )
    };

    // Phase 5: restore the frozen ancestor prefix, then this thread's own history.
    // 首轮用户 turn 判定需在 history move 前捕获（Phase 5.9 使用）。
    let is_first_user_turn = req.history_payloads.is_empty()
        && (!req.continuation
            || req
                .user_input_mailbox
                .as_ref()
                .is_some_and(|mailbox| mailbox.has_handed_off_inputs()));
    // 交接临时副本：TurnInput / V2ExecuteRequest 持有的有效集合在进入 transcript
    // 前计量；随后 move 进 transcript，局部副本不再存在（S2 已移除回退快照）。
    if memory_probe::observations_enabled() {
        memory_probe::log_payload_set(
            "executor_handoff",
            &req.session_id,
            &memory_probe::payload_set_snapshot(
                &req.history_payloads,
                req.history_payloads.capacity(),
            ),
        );
    }
    {
        let transcript_arc = v2_out.session.transcript();
        let mut transcript = transcript_arc.write();
        let old = std::mem::take(&mut *transcript);
        let ancestor_ids = inherited
            .payloads
            .iter()
            .map(|payload| payload.id())
            .collect::<std::collections::HashSet<_>>();
        let own: Vec<_> = req
            .history_payloads
            .into_iter()
            .filter(|payload| !ancestor_ids.contains(&payload.id()))
            .collect();
        let own_ids = own
            .iter()
            .map(|payload| payload.id())
            .collect::<std::collections::HashSet<_>>();
        *transcript = old
            .with_ancestor_payloads(inherited.payloads)
            .with_own_payloads(own);
        transcript.set_flags_batch(inherited.flags);
        transcript.set_flags_batch(
            own_flags
                .into_iter()
                .filter(|(id, _)| own_ids.contains(id))
                .collect(),
        );
    }
    // transcript 恢复后（继承区 + 自有区已装配）的基线。
    if memory_probe::observations_enabled() {
        v2_out
            .session
            .transcript()
            .read()
            .sample_memory("transcript_restored", &req.session_id);
    }

    // Phase 6: push 用户输入到 v2 queue（Receive 阶段消费）
    // [AsyncContinuation] continuation 内部续跑不 push 空 user prompt——
    // 空 human 不进入 transcript（保持 keepgoing 的"不写入空 human"约束由
    // 显式分支承担，而非复用 keepgoing 语义）；loop 仅消费已 route 的
    // Defer/Info 消息（bg 结果、workflow 完成等）。
    // Phase 6.2: 首轮用户 turn 的一次性受控通知（MCP 概览等）。
    // 仅在首个模型可见 turn（history 为空且非 continuation）触发：收集
    // middleware chain 的 `first_turn_reminder` 非空贡献，作为 Info 消息
    // （`<system-reminder>` 包裹，见 append_messages_to_transcript）在用户
    // Prompt **之后**入队——Receive drain 顺序为 user 输入在前、reminder
    // 在后（"加入到 user prompt"语义，不抢在用户输入前）。
    // 纯生成无记账：入队前失败/取消无副作用，下个首 turn 重新生成。
    if is_first_user_turn {
        match crate::agent::stages::middleware_runner::run_first_turn_reminders(&v2_out.context)
            .await
        {
            Ok(reminders) if !reminders.is_empty() => {
                for text in reminders {
                    if let Err(error) = v2_out
                        .context
                        .session
                        .queue
                        .enqueue(QueuedMessage::new(
                            MessageKind::Info,
                            V2MessageSource::SystemInjected,
                            BaseMessage::human(text),
                        ))
                        .await
                    {
                        tracing::warn!(%error, "first turn reminder enqueue failed");
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "[v2] first_turn_reminder hooks failed");
            }
        }
    }
    // Phase 6.5: clone recall_buffer 的 Arc，便于 Phase 8.5 在 context 被
    // run_react_loop 消费后仍可访问累积的 recall。
    let recall_buffer = Arc::clone(&v2_out.context.recall_buffer);
    // token_tracker 同样随 StageContext 被消费；保留共享句柄供 Phase 8
    // 把本轮累积的占用快照交回 AgentState（collect_result 的唯一取值来源）。
    let token_tracker = Arc::clone(&v2_out.context.compact.token_tracker);

    // Phase 7: 运行 v2 ReAct 循环
    // langfuse v2: capture attempt_id before move, emit AttemptStarted
    let loop_attempt_id = v2_out.context.attempt_id().to_string();
    let goal_controller = v2_out.context.goal_controller.clone();
    let loop_turn = Arc::clone(&v2_out.context.session.turn);
    if memory_probe::observations_enabled() {
        v2_out
            .session
            .transcript()
            .read()
            .sample_memory("turn_start", &req.session_id);
    }
    {
        // AttemptStarted 是事件流的一部分，发射点统一经 EventPublisher
        // （v1 直发路径的身份：attempt_id 取自 v2 循环，agent_id 为空降级）。
        let source = UnstampedEvent::new(
            loop_attempt_id.clone(),
            String::new(),
            None,
            EventDeliveryClass::Critical,
        );
        req.publisher.publish_event(
            &req.session_id,
            &source,
            ExecutorEvent::AttemptStarted {
                attempt_id: loop_attempt_id.clone(),
                session_id: req.session_id.clone(),
            },
        );
    }
    let loop_result =
        crate::agent::stages::run_react_loop(v2_out.context, DEFAULT_AGENT_MAX_ITERATIONS).await;

    // 终止错误也要让 active goal 有机会恢复：模型/流/compact/工具等失败结束
    // 当前 turn 后，GoalState 按恢复间隔重新投递 Required 消息；用户取消、
    // 预算耗尽与确定性配置错误由 `goal_recovery_reason` 排除。
    if let LoopResult::Error(error) = &loop_result {
        crate::goal::schedule_goal_recovery_after_error(
            goal_controller.as_ref(),
            error,
            loop_turn.is_cancelled(),
        )
        .await;
    }

    // HookStopped 在主会话按 Completed 语义结束：保留原先的 MQ steering
    // continuation 行为；子 Agent 的 HookStopped 已在 child runner 内消费。
    if matches!(
        &loop_result,
        LoopResult::Completed | LoopResult::HookStopped { .. }
    ) {
        let queue = v2_out.session.queue();
        match queue.has_ensure_processing().await {
            Ok(true) => {
                if let Some(ref tx) = req.continuation_notify {
                    let _ = tx.send(crate::session::exec::executor::ContinuationRequest {
                        session_id: req.session_id.clone(),
                        kind: BgTaskKind::Agent,
                        mq_steering: true,
                        pending_result: false,
                        recovery: false,
                    });
                    let queue_len = queue.len().await.unwrap_or(0);
                    tracing::debug!(
                        session_id = %req.session_id,
                        queue_len,
                        "[v2] MQ steering continuation notified after run_react_loop"
                    );
                }
            }
            Ok(false) => {}
            Err(error) => {
                // 查询失败不能当作「没有待处理工作」：交还 listener 重查，
                // 否则本轮结束前投递的 MQ 提醒会一直搁置到下一次入队。
                warn!(
                    session_id = %req.session_id,
                    %error,
                    "[v2] MQ steering check failed; requesting listener recheck"
                );
                queue.request_recheck();
            }
        }
    }

    // `run_react_loop` consumed StageContext, so all root EventBus senders have
    // been dropped. Wait for the forwarder to drain Observe/Render/State before
    // terminal classification can make AgentDone/TurnDone visible downstream.
    let forwarder_failure = match forwarder_handle.await {
        Ok(()) => None,
        Err(join_error) => {
            error!(session_id = %req.session_id, error = %join_error, "[v2] event forwarder failed");
            Some(ExecutionFailure::internal(format!(
                "Agent event forwarding failed: {join_error}"
            )))
        }
    };

    // Phase 8: 从 transcript 提取最终消息列表，构造 AgentState（兼容下游 PromptResult）
    // 前置：显式 flush 剩余积压，确保最终回答已落库。Barrier 失败是执行失败；
    // 此时不得把包含未持久化内容的 transcript snapshot 暴露给 host。
    // [SAFE] 先在 guard 作用域内同步提取 Send 的 writer 通道句柄（guard 语句结束即
    // drop，不跨 await），再经关联函数 `flush_via_tx` 异步等待 barrier——调用链
    // future 不持有 parking_lot guard，保持 Send（peri-tui 在 tokio::spawn 中调用本链）。
    let flush_tx = v2_out.session.transcript().read().persist_tx_handle();
    let flush_error = if let Some(tx) = flush_tx {
        MessageTranscript::flush_via_tx(&tx).await.err()
    } else {
        None
    };
    let history_commit_uncertain = v2_out
        .session
        .transcript()
        .read()
        .compaction_commit_state()
        .is_uncertain();
    let persistence_inconsistent = flush_error.is_some() || history_commit_uncertain;
    let persistence_failure = if persistence_inconsistent {
        if let Some(error) = &flush_error {
            error!(session_id = %req.session_id, attempt_id = %loop_attempt_id, stage = "transcript_flush", error = %format_args!("{error:#}"), causes = ?error.chain().map(ToString::to_string).collect::<Vec<_>>(), "[v2] phase 8 transcript flush failed");
        } else {
            error!(session_id = %req.session_id, "[v2] history persistence outcome is unconfirmed");
        }
        // A store call can commit before its future is cancelled or returns an error.
        // A successful writer barrier alone cannot confirm that lifecycle's memory view.
        // Preserve the durable prefix and require a cold reload; ID-only deletion cannot
        // roll back old flags and can destroy the only visible summary.
        v2_out.session.transcript().read().shutdown_persistence();
        Some(ExecutionFailure::internal(match &flush_error {
            Some(error) => {
                format!("Conversation persistence failed: {error:#}; reload the session to recover")
            }
            None => {
                "Conversation persistence outcome is unconfirmed; reload the session to recover"
                    .to_owned()
            }
        }))
    } else {
        None
    };
    let (messages, persisted_payloads, history_replaced_by_compaction) =
        if persistence_failure.is_some() {
            // 提交结果不确定时，磁盘前缀是唯一权威。不得把本轮开始前的完整正文
            // 伪装成可继续结果返回；宿主会据此进入 ReloadRequired 并从存储恢复。
            (Vec::new(), Vec::new(), false)
        } else {
            let transcript = v2_out.session.transcript();
            let transcript = transcript.read();
            let messages: Vec<BaseMessage> =
                transcript.visible_messages().into_iter().cloned().collect();
            (
                messages,
                // 跨 turn 快照只携带当前有效集合（与上面的 visible 出口同一范围）：
                // 被 Full Compact 释放的 own 历史不在其中，完整历史走存储读取。
                transcript.active_payloads(),
                transcript.full_compaction_committed(),
            )
        };
    // 结果交接临时副本：Host 采纳的 payload 集与 AgentState 消息投影分别计量。
    if memory_probe::observations_enabled() {
        let transcript = v2_out.session.transcript();
        transcript.read().sample_memory("turn_end", &req.session_id);
        memory_probe::log_payload_set(
            "executor_result",
            &req.session_id,
            &memory_probe::payload_set_snapshot(&persisted_payloads, persisted_payloads.capacity()),
        );
        memory_probe::log_message_set(
            "executor_agent_state",
            &req.session_id,
            &memory_probe::message_set_snapshot(&messages, messages.capacity()),
        );
    }
    let mut agent_state = AgentState::with_messages(req.cwd.clone(), messages);
    agent_state.set_context("session_id", &req.session_id);
    agent_state.set_context("run_id", uuid::Uuid::now_v7().to_string());
    // 本轮真实累积的 tracker 随 StageContext 一起结束；回填到结果态，
    // 让 collect_result 读到最近一次有效占用而不是默认空 tracker。
    agent_state.token_tracker = token_tracker.read().clone();

    // Phase 8.5: 把 v2 recall_buffer（middleware hook 期间累积）灌入 agent_state。
    // 下游 collect_result() 调用 agent_state.drain_recall() 取出 recall_items，
    // 必须先迁移到 agent_state 才能复用 v1 的 drain 路径。
    //
    // v2 路径下 middleware hook 在临时 AgentState 上 push_recall（见
    // middleware_runner::restore_from_agent_state），restore 时 drain 到
    // StageContext.recall_buffer；循环结束后（context 已被 run_react_loop
    // 消费）从 Phase 6.5 clone 的 Arc 取回累积的 recall。
    {
        let recalls: Vec<String> = recall_buffer.write().drain(..).collect();
        for r in recalls {
            agent_state.push_recall(r);
        }
    }

    // Phase 9: 映射 LoopResult → ExecOutcome。cancel 在 transcript flush 之后
    // 只采样一次，后续 failure / AttemptEnded / cascade / outcome 共用同一分类。
    let sampled_cancel = req.cancel.is_cancelled();
    let finalization_failed = persistence_failure.is_some() || forwarder_failure.is_some();
    let terminal = match persistence_failure.or(forwarder_failure) {
        Some(failure) => loop_terminal::internal_failure_terminal(failure),
        None => loop_terminal::classify_loop_terminal(&loop_result, sampled_cancel),
    };
    if let (Some(mailbox), Some(ticket)) = (&req.user_input_mailbox, &input_ticket) {
        use crate::session::user_input_mailbox::UserInputAttemptOutcome;
        let outcome = if terminal.ok {
            UserInputAttemptOutcome::Completed
        } else if terminal.stop_reason == PromptStopReason::Cancelled {
            UserInputAttemptOutcome::Interrupted
        } else {
            UserInputAttemptOutcome::Failed
        };
        mailbox.record_attempt_outcome(ticket, outcome);
        if persistence_inconsistent {
            mailbox.invalidate();
        }
    }
    loop_terminal::log_loop_terminal(
        &req.session_id,
        &loop_attempt_id,
        &loop_result,
        &terminal,
        finalization_failed,
    );
    // 对非 Interrupted/MaxIterations/cancel 的致命错误，通知 TUI 显示红色错误提示
    // （与 failure 共享同一 fatal 判定：fatal ↔ 发射；message 同一来源）
    if let Some(f) = &terminal.failure {
        // 发射点统一经 EventPublisher
        let source = UnstampedEvent::new(
            loop_attempt_id.clone(),
            String::new(),
            None,
            EventDeliveryClass::Critical,
        );
        req.publisher.publish_event(
            &req.session_id,
            &source,
            ExecutorEvent::AgentExecutionFailed {
                message: f.public_message.clone(),
            },
        );
    }

    // langfuse v2: emit AttemptEnded
    {
        // 发射点统一经 EventPublisher（AttemptEnded 是事件流终末事件）
        let source = UnstampedEvent::new(
            loop_attempt_id.clone(),
            String::new(),
            None,
            EventDeliveryClass::Critical,
        );
        req.publisher.publish_event(
            &req.session_id,
            &source,
            ExecutorEvent::AttemptEnded {
                attempt_id: loop_attempt_id,
                session_id: req.session_id.clone(),
                status: terminal.turn_status,
                error_kind: terminal.turn_error_kind,
            },
        );
    }

    // Cancel cascade children when this agent is cancelled
    let steer_interruption = req
        .user_input_mailbox
        .as_ref()
        .zip(input_ticket.as_ref())
        .is_some_and(|(mailbox, ticket)| mailbox.is_steer_interruption(ticket));
    if terminal.stop_reason == PromptStopReason::Cancelled && !steer_interruption {
        (req.cancel_cascade)(&req.session_id);
    }

    ExecOutcome {
        execution_binding: Some(loop_turn.execution_binding()),
        ok: terminal.ok,
        stop_reason: terminal.stop_reason,
        failure: terminal.failure,
        history_replaced_by_compaction,
        persisted_payloads,
        persistence_inconsistent,
        agent_state,
    }
}

#[cfg(test)]
#[path = "terminal_diagnostic_test.rs"]
mod diagnostic_tests;

#[cfg(test)]
#[path = "v2_execute_test.rs"]
mod forwarder_tests;

impl Debug for StageBuildRequest {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StageBuildRequest")
            .field("cached_llm_present", &self.cached_llm.is_some())
            .field("agent_overrides_present", &self.agent_overrides.is_some())
            .field("preload_skills_len", &self.preload_skills.len())
            .field(
                "child_handler_factory_present",
                &self.child_handler_factory.is_some(),
            )
            .field("auxiliary_model_present", &self.auxiliary_model.is_some())
            .field("goal_controller_present", &self.goal_controller.is_some())
            .field("task_manager_present", &self.task_manager.is_some())
            .field("on_bg_complete_present", &self.on_bg_complete.is_some())
            .finish_non_exhaustive()
    }
}

impl Debug for V2ExecuteRequest {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("V2ExecuteRequest")
            .field("session_id", &self.session_id)
            .field(
                "user_input_mailbox_present",
                &self.user_input_mailbox.is_some(),
            )
            .field(
                "async_result_mailbox_present",
                &self.async_result_mailbox.is_some(),
            )
            .field("cwd", &self.cwd)
            .field(
                "session_resources_present",
                &self.session_resources.is_some(),
            )
            .field("thread_id_present", &self.thread_id.is_some())
            .field("history_payloads_len", &self.history_payloads.len())
            .field("cached_llm_present", &self.cached_llm.is_some())
            .field("task_manager_present", &self.task_manager.is_some())
            .field("continuation", &self.continuation)
            .field("agent_overrides_present", &self.agent_overrides.is_some())
            .field("preload_skills_len", &self.preload_skills.len())
            .field(
                "child_handler_factory_present",
                &self.child_handler_factory.is_some(),
            )
            .field("auxiliary_model_present", &self.auxiliary_model.is_some())
            .field("goal_controller_present", &self.goal_controller.is_some())
            .field("on_bg_complete_present", &self.on_bg_complete.is_some())
            .field(
                "continuation_notify_present",
                &self.continuation_notify.is_some(),
            )
            .field("plugin_guidance_len", &self.plugin_guidance.len())
            .finish_non_exhaustive()
    }
}
