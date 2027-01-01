//! Shared user/continuation prompt dispatch under the per-session serialization lock.

use std::sync::Arc;

use super::continuation;
use super::work_state::settle_work_state_with_retry;
use peri_acp_types::thread::ThreadId;
use serde_json::Value;

use super::AcpServerConfig;
use super::PromptLocks;
use super::SharedSessions;
use crate::transport::types::AcpError;

mod admission;
use admission::{
    post_commit_cancellation, rollback_turn_admission, withdraw_unstarted_work_intent,
    PostCommitCancellation,
};
mod post_attempt;
pub(super) use post_attempt::settle_cancelled_recovery;

async fn prompt_lock_for(locks: &PromptLocks, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    locks
        .lock()
        .await
        .entry(session_id.to_owned())
        .or_default()
        .clone()
}

#[derive(Clone, Copy)]
pub(crate) enum PromptOrigin {
    User,
    QueuedUser,
    Continuation {
        /// 由恢复启动门发出：早失败要反馈给恢复协调器，供下一次显式进入重试。
        recovery: bool,
    },
    Scheduled,
}

impl PromptOrigin {
    pub(super) fn run_kind(self) -> crate::session::event_sink::RunKind {
        use crate::session::event_sink::RunKind;
        match self {
            Self::User | Self::Scheduled => RunKind::Execution,
            Self::QueuedUser => RunKind::Queued,
            Self::Continuation { .. } => RunKind::Continuation,
        }
    }
}

/// 用户 prompt 与内部 AsyncContinuation 的**共享执行路径**。
///
/// 复用同一套：AgentPool 取出/归还、per-session prompt lock、run_prompt 后处理
/// （history 持久化 / cancel 回滚 / recall 回写）、prediction fork。continuation
/// 不发送 ACP response（无 request id），且不触发 prediction。
///
/// 用户 prompt 与当前运行态的内部续跑共享同一序列化入口。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_prompt_turn(
    params: Value,
    origin: PromptOrigin,
    continuation_epoch: Option<u64>,
    sessions: &SharedSessions,
    prompt_locks: &PromptLocks,
    transport: &Arc<dyn crate::transport::AcpTransport>,
    cfg: &AcpServerConfig,
    cont_tx: &tokio::sync::mpsc::UnboundedSender<crate::session::executor::ContinuationRequest>,
) -> Result<Value, AcpError> {
    dispatch_prompt_turn_with_input(
        params,
        origin,
        continuation_epoch,
        sessions,
        prompt_locks,
        transport,
        cfg,
        cont_tx,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_prompt_turn_with_input(
    params: Value,
    origin: PromptOrigin,
    continuation_epoch: Option<u64>,
    sessions: &SharedSessions,
    prompt_locks: &PromptLocks,
    transport: &Arc<dyn crate::transport::AcpTransport>,
    cfg: &AcpServerConfig,
    cont_tx: &tokio::sync::mpsc::UnboundedSender<crate::session::executor::ContinuationRequest>,
    input_ticket: Option<super::user_input::UserInputRun>,
) -> Result<Value, AcpError> {
    let is_continuation = !matches!(origin, PromptOrigin::User);
    // 恢复启动门发出的 continuation。监听器也可能先取得同一提醒的执行权。
    let recovery_origin = matches!(origin, PromptOrigin::Continuation { recovery: true, .. });
    let prompt_session_id = super::extract_session_id(&params, "").to_string();
    let environment = sessions
        .lock()
        .await
        .get(&prompt_session_id)
        .and_then(|state| state.environment.clone());
    let cfg = environment.as_ref().map(|env| &env.cfg).unwrap_or(cfg);
    super::recovery::wiring::ensure_execution_allowed(cfg, &prompt_session_id)?;
    {
        let sessions = sessions.lock().await;
        let state = sessions
            .get(&prompt_session_id)
            .ok_or_else(|| AcpError::new(-32602, "session not found"))?;
        if state.closing || state.close_in_flight > 0 {
            return Err(AcpError::new(-32010, "Session is closing"));
        }
        if cfg
            .session_manager
            .get_session(&prompt_session_id)
            .is_some_and(|session| session.cancel_token.is_cancelled())
        {
            return Err(AcpError::new(-32010, "Session runtime is no longer active"));
        }
    }
    // 等待 session 锁之前的先行检查：只复核已记录证据，让绑定已失效的提交立刻失败，
    // 而不是先排队等锁。本次准入的权威复核在取得锁之后（见下方 validate_expected）。
    super::workspace::reassert_expected(cfg, &prompt_session_id, None).await?;

    // 用户显式新 prompt 清掉未运行的 continuation（scheduler 的原子 take 与
    // epoch 校验保证不会重复/过期执行）。必须在等待 prompt lock 前递增代际，
    // 使已排队的 continuation 失效；continuation 自身仅在真正拿到锁后才标记
    // in_flight，避免其尚在排队时掩盖对原 prompt 的取消。
    if !is_continuation {
        let mut sessions = sessions.lock().await;
        if let Some(state) = sessions.get_mut(&prompt_session_id) {
            state.continuation_epoch += 1;
        }
    }

    let prompt_lock = prompt_lock_for(prompt_locks, &prompt_session_id).await;

    // Serialize prompts per session: wait for any in-flight prompt to finish so the next
    // turn sees the adopted effective history (or ReloadRequired) instead of a HandedOff
    // empty container.
    let _guard = prompt_lock.lock().await;
    // 任何发起方式（包括 listener）都必须先独占同一线程，再重查 MQ 与发布令牌。
    let (thread, dispatch_guard) =
        admission::protect_dispatch(cfg, sessions, &prompt_session_id, origin).await?;
    if recovery_origin && dispatch_guard.is_local() {
        // 先前的准备可能已经过期。锁内复读工作意图与终态，后面再查 MQ。
        let resources = cfg.session_manager.session_resources();
        match resources.load_session_meta(&thread).await {
            Ok(meta)
                if !meta.agent_status.is_terminal()
                    && meta.work_state == peri_acp_types::thread::WorkState::Working => {}
            Ok(_) => {
                mark_recovery_launch_failed(cfg, &prompt_session_id);
                return Ok(Value::Null);
            }
            Err(error) => {
                mark_recovery_launch_failed(cfg, &prompt_session_id);
                return Err(work_intent_error(Some(&thread), error.to_string()));
            }
        }
    }
    // 本次准入发布的令牌。未移交执行器就返回（错误、取消、attach 失败等）时只撤销
    // 这一个；后续轮次的令牌可能已被替换，按身份比较避免误清（#196 P2 复审）。
    let mut admitted_cancel: Option<tokio_util::sync::CancellationToken> = None;
    let foreground_inputs = if continuation_epoch.is_none() {
        let queue = cfg
            .session_manager
            .v2_queue_for(&prompt_session_id)
            .ok_or_else(|| AcpError::new(-32602, "session runtime not found"))?;
        let deadline = tokio::time::Instant::now() + super::activation::DISPATCH_RECHECK_BUDGET;
        match super::activation::checked_dispatch_query(
            &prompt_session_id,
            "mq_foreground",
            deadline,
            || queue.activation_ids(),
        )
        .await
        {
            Ok(ids) => Some(ids),
            // 资格查询只是准入记录；存储查询失败不能越过工作意图提交直接拒绝用户输入。
            Err(error) => {
                tracing::warn!(
                    session_id = %prompt_session_id,
                    %error,
                    "foreground MQ admission query failed; dispatching without recorded inputs"
                );
                queue.request_recheck();
                None
            }
        }
    } else {
        None
    };
    let (generation, structure) = {
        let mut sessions = sessions.lock().await;
        let state = sessions
            .get_mut(&prompt_session_id)
            .ok_or_else(|| AcpError::new(-32602, "session not found"))?;
        if state.thread_id != thread {
            return Err(AcpError::new(
                -32010,
                "Session thread changed during dispatch",
            ));
        }
        if state.closing || state.close_in_flight > 0 {
            return Err(AcpError::new(-32010, "Session is closing"));
        }
        if cfg
            .session_manager
            .get_session(&prompt_session_id)
            .is_some_and(|session| session.cancel_token.is_cancelled())
        {
            return Err(AcpError::new(-32010, "Session runtime is no longer active"));
        }
        // 准入闸门与令牌发布必须同锁：close 先置闸门再取消令牌，若令牌还没发布
        // 就无从取消，已准入的轮次会在关闭等锁期间开跑并把 close 拖到超时
        // （#196 P2）。epoch 入口（续跑 / 定时）在下方提交段原子发布令牌；
        // 用户 prompt 与队列输入在这里发布。
        if continuation_epoch.is_none() {
            // Stop 也会撤销还在等锁的排队输入。与令牌发布同锁检查预约，
            // 防止旧 ticket 冒充新用户授权，直到 attach 时才被发现。
            if matches!(origin, PromptOrigin::QueuedUser)
                && !input_ticket.as_ref().is_some_and(|run| {
                    cfg.session_manager
                        .user_input_mailbox_for(&prompt_session_id)
                        .is_some_and(|mailbox| mailbox.is_active_ticket(&run.ticket))
                })
            {
                return Ok(Value::Null);
            }
            if let Some(runtime) = cfg.session_manager.get_session(&prompt_session_id) {
                runtime
                    .activation
                    .admit(foreground_inputs.unwrap_or_default().into());
                runtime.activation.allow();
            }
            let token = tokio_util::sync::CancellationToken::new();
            state.cancel_token = Some(token.clone());
            admitted_cancel = Some(token);
        }
        (state.session_generation, state.structure_version)
    };
    #[cfg(test)]
    admission_gate::wait(&format!("{prompt_session_id}:admitted")).await;
    if let Err(error) = super::workspace::validate_expected(cfg, &prompt_session_id, None).await {
        rollback_turn_admission(
            cfg,
            sessions,
            &prompt_session_id,
            is_continuation,
            admitted_cancel.as_ref(),
        )
        .await;
        return Err(error);
    }
    if let Some(epoch) = continuation_epoch {
        #[cfg(test)]
        admission_gate::wait(&prompt_session_id).await;
        // 查询失败绝不等价于空队列。到期后给 retained listener 留下复查请求。
        let Some(runtime) = cfg.session_manager.get_session(&prompt_session_id) else {
            return Ok(Value::Null);
        };
        let activation = Arc::clone(&runtime.activation);
        let queue = runtime.v2_message_queue.clone();
        drop(runtime);
        let deadline = tokio::time::Instant::now() + super::activation::DISPATCH_RECHECK_BUDGET;
        let inputs = match super::activation::checked_dispatch_query(
            &prompt_session_id,
            "mq_continuation",
            deadline,
            || queue.activation_ids(),
        )
        .await
        {
            Ok(ids) => ids,
            Err(error) => {
                return Ok(abort_continuation_query_error(
                    cfg,
                    &prompt_session_id,
                    "mq_continuation",
                    &error,
                    recovery_origin,
                ))
            }
        };
        let allowed = match origin {
            PromptOrigin::Scheduled => activation.eligible_for_schedule(&inputs),
            PromptOrigin::Continuation { recovery: true } => {
                activation.is_allowed() && activation.eligible(&inputs)
            }
            _ => activation.eligible(&inputs),
        };
        if inputs.is_empty() || !allowed {
            if recovery_origin {
                mark_recovery_launch_failed(cfg, &prompt_session_id);
            }
            return Ok(Value::Null);
        }
        // 查询期间可能已过去数轮重查预算；最终准入必须复核代际与取消事实，
        // 否则查询之后到达的 Stop/新 prompt 仍会放行一次模型调用。
        #[cfg(test)]
        admission_gate::wait(&format!("{prompt_session_id}:before_final_admission")).await;
        let dispatchable = {
            let mut sessions = sessions.lock().await;
            sessions.get_mut(&prompt_session_id).is_some_and(|state| {
                if state.closing || state.close_in_flight > 0 {
                    return false;
                }
                if !continuation::continuation_still_valid(state, epoch) {
                    return false;
                }
                if state
                    .cancel_token
                    .as_ref()
                    .is_some_and(|token| token.is_cancelled())
                {
                    return false;
                }
                let Some(runtime) = cfg.session_manager.get_session(&prompt_session_id) else {
                    return false;
                };
                if runtime.cancel_token.is_cancelled()
                    || !Arc::ptr_eq(&runtime.activation, &activation)
                {
                    return false;
                }
                activation.admit(inputs.into());
                state.continuation_in_flight = true;
                // 冷恢复的委派可能跨多次执行。父级显式取消任务仍须能撤销后续尝试。
                let token = runtime
                    .recovery_task_cancel()
                    .map(|cancel| cancel.child_token())
                    .unwrap_or_default();
                state.cancel_token = Some(token.clone());
                admitted_cancel = Some(token);
                true
            })
        };
        if !dispatchable {
            if recovery_origin {
                mark_recovery_launch_failed(cfg, &prompt_session_id);
            }
            return Ok(serde_json::Value::Null);
        }
        #[cfg(test)]
        admission_gate::wait(&format!("{prompt_session_id}:committed")).await;
    }

    // 用户 prompt 的令牌在准入段发布，之后仍要经过工作区校验与排队等待。
    // 这段时间到达的 Stop/关闭必须在这里止损，否则会先提交工作意图再发起模型调用。
    if continuation_epoch.is_none() {
        let admission = {
            let sessions = sessions.lock().await;
            sessions.get(&prompt_session_id).map(|state| {
                if state.closing || state.close_in_flight > 0 {
                    Err(AcpError::new(-32010, "Session is closing"))
                } else if state
                    .cancel_token
                    .as_ref()
                    .is_some_and(|token| token.is_cancelled())
                {
                    Ok(false)
                } else {
                    Ok(true)
                }
            })
        };
        match admission {
            None => return Err(AcpError::new(-32602, "session not found")),
            Some(Err(error)) => {
                rollback_turn_admission(
                    cfg,
                    sessions,
                    &prompt_session_id,
                    is_continuation,
                    admitted_cancel.as_ref(),
                )
                .await;
                return Err(error);
            }
            Some(Ok(false)) => {
                rollback_turn_admission(
                    cfg,
                    sessions,
                    &prompt_session_id,
                    is_continuation,
                    admitted_cancel.as_ref(),
                )
                .await;
                return Ok(serde_json::Value::Null);
            }
            Some(Ok(true)) => {}
        }
    }

    #[cfg(test)]
    admission_gate::wait(&format!("{prompt_session_id}:before_work_intent")).await;

    // 准入已通过、执行尚未开始：先提交 durable 工作意图。进程若在这一刻退出，
    // 下次进入仍能看出这一轮需要继续；提交失败必须拒绝本轮，不能在没有续跑意图
    // 证据的情况下放行模型调用。
    let still_bound = sessions
        .lock()
        .await
        .get(&prompt_session_id)
        .is_some_and(|state| state.thread_id == thread);
    let Some(token) = admitted_cancel.as_ref().filter(|_| still_bound) else {
        rollback_turn_admission(
            cfg,
            sessions,
            &prompt_session_id,
            is_continuation,
            admitted_cancel.as_ref(),
        )
        .await;
        return Err(work_intent_error(
            None,
            "session thread or admission is missing".to_owned(),
        ));
    };
    // 恢复 child 的父级运行登记必须发生在准入之后、模型调用之前：只有真正获得
    // 本次 turn 资格的 child 才进入父任务投影。恢复提醒可能先被激活监听拉起
    // （`recovery_origin=false`），因此按投递事实而不是启动来源判定；登记失败
    // 撤销启动资格，提醒与准入留给下一次显式进入重试。
    if is_continuation {
        if let Err(error) =
            super::recovery::register_recovered_child_for_turn(cfg, sessions, &prompt_session_id)
                .await
        {
            rollback_turn_admission(
                cfg,
                sessions,
                &prompt_session_id,
                is_continuation,
                admitted_cancel.as_ref(),
            )
            .await;
            if recovery_origin {
                mark_recovery_launch_failed(cfg, &prompt_session_id);
            }
            tracing::warn!(
                session_id = %prompt_session_id,
                %error,
                "recovery: parent task registration failed; launch rolled back"
            );
            return Ok(serde_json::Value::Null);
        }
    }
    let intent = super::work_state::begin_work(
        cfg.session_manager.session_resources().as_ref(),
        &thread,
        origin,
        token,
    )
    .await;
    #[cfg(test)]
    admission_gate::wait(&format!("{prompt_session_id}:after_work_intent")).await;
    if !matches!(intent, Ok(true)) {
        rollback_turn_admission(
            cfg,
            sessions,
            &prompt_session_id,
            is_continuation,
            admitted_cancel.as_ref(),
        )
        .await;
        // 已登记但尚未开始执行的父任务必须收尾；没有投递时是 no-op。
        super::recovery::abort_recovery_launch(cfg, &prompt_session_id);
        if recovery_origin {
            mark_recovery_launch_failed(cfg, &prompt_session_id);
        }
        let Err(error) = intent else {
            // Stop 已赢得这次竞争。未移交 MQ，不撤回别人的工作意图，也不重试。
            return Ok(Value::Null);
        };
        tracing::error!(
            session_id = %prompt_session_id,
            %error,
            "work state write before prompt failed; prompt rejected"
        );
        return Err(work_intent_error(Some(&thread), error.to_string()));
    }
    // 主动写入成功后仍可能到达取消。尚未启动的用户请求在这里撤回；
    // 续跑在执行器中按取消轮次收尾。
    if continuation_epoch.is_none() {
        let post_commit = post_commit_cancellation(sessions, &prompt_session_id).await;
        if !matches!(post_commit, PostCommitCancellation::Open) {
            rollback_turn_admission(
                cfg,
                sessions,
                &prompt_session_id,
                is_continuation,
                admitted_cancel.as_ref(),
            )
            .await;
            super::recovery::abort_recovery_launch(cfg, &prompt_session_id);
            if recovery_origin {
                mark_recovery_launch_failed(cfg, &prompt_session_id);
            }
            withdraw_unstarted_work_intent(
                cfg,
                &prompt_session_id,
                &thread,
                matches!(post_commit, PostCommitCancellation::Stop),
            )
            .await;
            return Ok(serde_json::Value::Null);
        }
    }

    // 冷 child 恢复的本轮把终态、工作意图与结果消息交给一次原子结算（§5.3）：
    // 在 run_prompt 前标记，finish_prompt_turn 据此跳过独立的 work_state 写入。
    let recovery_activation = cfg
        .session_manager
        .get_session(&prompt_session_id)
        .filter(|runtime| runtime.recovery_parent().is_some())
        .map(|runtime| Arc::clone(&runtime.activation));
    if recovery_activation.is_some() {
        let mut sessions = sessions.lock().await;
        if let Some(state) = sessions.get_mut(&prompt_session_id) {
            state.recovery_settlement_pending = true;
        }
    }

    // 取出 AgentPool 必须在 prompt lock 之内：continuation 与用户 prompt 共用同一把
    // per-session 锁，若在锁外取出，并发的用户 prompt 会取走被 `mem::replace`
    // 换出的空池并先行归还，导致两轮共享同一缓存的两个池实例互相覆盖、
    // 缓存丢失（跨轮次热缓存是本池的核心价值）。归还仍在锁内（函数末尾）。
    let pool_arc = {
        let mut sessions = sessions.lock().await;
        let pool = match sessions.get_mut(&prompt_session_id) {
            Some(state) => std::mem::take(&mut state.agent_pool),
            None => Default::default(),
        };
        Arc::new(parking_lot::Mutex::new(pool))
    };

    let completion = crate::session::event_sink::AttemptCompletion::default();
    let outcome = super::prompt::run_prompt_with_outcome(
        params,
        sessions,
        cfg,
        transport,
        pool_arc.clone(),
        Some(cont_tx.clone()),
        origin,
        input_ticket,
        Some(completion.clone()),
    )
    .await;
    let (result, prediction_execution, unstarted, child_output) = match outcome {
        Ok(outcome) => (
            Ok(outcome.response),
            outcome.execution_binding,
            outcome.unstarted,
            outcome.child_output,
        ),
        Err(error) => (Err(error), None, false, None),
    };

    // Attachment was superseded or the user stopped a deferred read before handoff.
    if unstarted {
        // queued input 的 ticket 被 Stop 撤销时 attachment 返回 `Null`：停止意图已经
        // 落库，但本轮此前提交的 `working` 还留着，会让 thread 被当作可恢复工作。
        // 取消事实必须在回滚准入清除令牌之前读取。
        let stopped = matches!(
            post_commit_cancellation(sessions, &prompt_session_id).await,
            PostCommitCancellation::Stop
        );
        rollback_turn_admission(
            cfg,
            sessions,
            &prompt_session_id,
            is_continuation,
            admitted_cancel.as_ref(),
        )
        .await;
        withdraw_unstarted_work_intent(cfg, &prompt_session_id, &thread, stopped).await;
    }

    // Prediction remains admitted before pool restoration and while the prompt lock is held.
    // MetaHarness 在会话准入时冻结；关闭后在这里短路，不排 task、不发预测请求。
    if !is_continuation && result.is_ok() {
        let states = sessions.lock().await;
        if let Some(state) = states.get(&prompt_session_id).filter(|state| {
            state.session_generation == generation
                && state.structure_version == structure
                && state.owns_effective_context()
                && super::prediction::prediction_admitted(state.frozen.as_ref())
        }) {
            super::prediction::spawn_prediction(
                transport,
                &prompt_session_id,
                sessions,
                cfg,
                prediction_execution,
                state,
            );
        }
    }
    if !unstarted
        && result.is_ok()
        && cfg
            .session_manager
            .get_caps(&prompt_session_id)
            .uses_event_schema_two()
    {
        super::prompt::defer_long_context(sessions, &prompt_session_id, generation, structure)
            .await;
    }

    // 启动门和监听器可以同时投递重查提示。监听器先获准并在 Receive 前
    // 失败时，同一条恢复提醒仍在 MQ，需要保留 working；查询失败是未知，
    // 不折算为已确认的恢复提醒，只交还监听器重查。
    let listener_recovery = if result.is_err()
        && matches!(origin, PromptOrigin::Continuation { recovery: false })
    {
        match cfg.session_manager.v2_queue_for(&prompt_session_id) {
            Some(queue) => match queue
                .has_pending_defer(&peri_acp_types::session::MessageSource::SessionRecovery)
                .await
            {
                Ok(pending) => pending,
                Err(error) => {
                    tracing::warn!(
                        %prompt_session_id,
                        %error,
                        "cannot verify recovery after failed dispatch; requesting listener recheck"
                    );
                    queue.request_recheck();
                    false
                }
            },
            None => false,
        }
    } else {
        false
    };
    let mut abandoned_thread = None;
    let mut recovery_early_failure = false;
    {
        let mut sessions = sessions.lock().await;
        if let Some(state) = sessions.get_mut(&prompt_session_id) {
            // 保活探针仍需看到冷恢复的结算，直至结果提交或移交重试。
            let recovery_settlement_pending = state.recovery_settlement_pending;
            state.continuation_in_flight = false;
            if result.is_err() {
                // Early assembly/controller errors may precede finish_prompt_turn.
                // The prompt lock still identifies this attempt as the sole writer.
                // 只有还能取到本轮令牌才说明本轮从未收尾：否则错误只是收尾后的
                // wire 投影，工作意图已经写好（可能是 stopped），不得覆盖。
                // 恢复结算由 finalize 统一写终态与工作意图，这里不能再单独写 idle。
                let never_finished = admitted_cancel
                    .as_ref()
                    .is_some_and(|token| state.cancel_token.as_ref() == Some(token));
                if never_finished {
                    state.cancel_token = None;
                }
                // 恢复来源的本轮早失败：既可能是冷 child 的恢复结算，也可能是
                // 根/child 的恢复启动 continuation。保留 working 与提醒，供下一次
                // 显式进入重试；不能按普通中断回收成 idle。
                let recovery_attempt =
                    recovery_settlement_pending || recovery_origin || listener_recovery;
                if never_finished && recovery_attempt {
                    recovery_early_failure = true;
                    state.continuation_epoch += 1;
                    if let Some(activation) = &recovery_activation {
                        // 同一提醒可同时触发 listener 与恢复启动门。撤销路由前
                        // 先阻止旧请求在没有接收人的情况下再次执行。
                        activation.pause_failed_child_recovery();
                    }
                } else if never_finished {
                    abandoned_thread = Some(state.thread_id.clone());
                }
            }
            if let Ok(mutex) = Arc::try_unwrap(pool_arc) {
                state.agent_pool = mutex.into_inner();
            }
        }
    }
    // 恢复 turn 在进入收尾前明确失败：本轮没有产生可结算的终态。按设计 §5.1
    // 不伪造完成或取消，保留 `working` 与原提醒供下一次显式进入重试；同时把当前
    // MQ 水位记为失败水位，避免遗留提醒立刻触发第二次自动尝试。
    if recovery_early_failure {
        // 进程内事实：本次恢复启动没有跑到 Receive。下一次显式进入读取并清除，
        // 允许采纳同一提醒重试；此处不做任何自动重试。
        let runtime = cfg.session_manager.get_session(&prompt_session_id);
        if let Some(runtime) = runtime {
            runtime.mark_recovery_launch_failed();
            runtime.activation.record_failed_attempt();
        }
    }
    // 准入后从未进入收尾的尝试按「明确失败」回收工作意图，避免 `working` 无限期滞留。
    // 回收同样走收尾口径：仍需处理的新消息留在 MQ 时保持 `working`，显式停止不被解除，
    // 收尾阶段 turn 已经结束，失败只能重试并显式告警，不能伪装成成功。
    if let Some(thread_id) = abandoned_thread {
        if let Err(error) = settle_work_state_with_retry(
            cfg.session_manager.session_resources(),
            &ThreadId::from(thread_id),
        )
        .await
        {
            tracing::error!(
                session_id = %prompt_session_id,
                %error,
                "work state recovery after aborted prompt failed"
            );
        }
    }

    // 模型结束当前 Loop 不等于委派已完成。保留原父级绑定，由新结果的 MQ 激活
    // 继续运行；取消、失败和超限仍立即收尾。
    let follow_up = if recovery_activation.is_some() {
        let ticket = cfg
            .session_manager
            .get_session(&prompt_session_id)
            .and_then(|runtime| {
                let slot = runtime.recovery_parent.lock();
                slot.as_ref()?.task.as_ref().map(|task| task.ticket.clone())
            });
        let pending = async {
            result
                .as_ref()
                .is_ok_and(|value| value["stopReason"] == "end_turn")
                && super::pending_continuation::PendingContinuationProbe::new(sessions, cfg)
                    .pending_continuation(&prompt_session_id)
                    .await
        };
        match ticket {
            Some(ticket) => ticket.retain_agent_inbox(pending).await,
            None => pending.await,
        }
    } else {
        false
    };
    let recovery_delivery = if follow_up {
        // 监听器可能仍持有本轮执行中的快照，交接时重新订阅父任务的取消。
        if let Some(queue) = cfg.session_manager.v2_queue_for(&prompt_session_id) {
            queue.request_recheck();
        }
        None
    } else {
        cfg.session_manager
            .get_session(&prompt_session_id)
            .and_then(|runtime| runtime.take_recovery_parent())
    };
    if let Some(delivery) = recovery_delivery {
        if recovery_early_failure {
            super::recovery::finish_recovered_child_without_result(cfg, &delivery);
        } else {
            #[cfg(test)]
            admission_gate::wait(&format!("{prompt_session_id}:before_delivery")).await;
            super::recovery::deliver_child_turn(
                cfg,
                sessions,
                &prompt_session_id,
                &delivery,
                super::recovery::turn_outcome(&result, child_output.as_deref()),
            )
            .await;
        }
    }

    let pending_continuation =
        post_attempt::schedule_next(&prompt_session_id, sessions, cfg, cont_tx).await;
    // 下一 Attempt 仍要等同一把锁：先发布本次 idle，再允许下一次 running。
    completion
        .publish(transport.as_ref(), result.is_err(), pending_continuation)
        .await;
    drop(dispatch_guard);
    drop(_guard);
    result
}

/// 准入前工作意图提交失败：确定性拒绝，不进入模型调用。
fn work_intent_error(thread_id: Option<&str>, detail: String) -> AcpError {
    AcpError::new(
        -32603,
        format!("work state write before prompt failed: {detail}"),
    )
    .with_data(serde_json::json!({
        "reason": "work_intent_commit_failed",
        "threadId": thread_id,
        "detail": detail,
    }))
}

/// 恢复启动的 continuation 在 Receive 前失败：写进程内标记，下一次显式进入
/// 据此清除 Launched 占位并重新采纳提醒。用户 prompt 与非恢复续跑不写。
fn mark_recovery_launch_failed(cfg: &AcpServerConfig, session_id: &str) {
    if let Some(runtime) = cfg.session_manager.get_session(session_id) {
        runtime.mark_recovery_launch_failed();
    }
}

/// 二次资格查询在预算内仍无法回答：保留重查责任后放弃本轮。
///
/// 查询错误不等于「没有工作」；一次瞬时存储故障不能消耗掉已消费的唤醒。
/// 返回 `Null` 与既有 superseded 跳过路径一致，区别是 listener 会被重新唤醒。
fn abort_continuation_query_error(
    cfg: &AcpServerConfig,
    session_id: &str,
    query: &'static str,
    error: &str,
    recovery_origin: bool,
) -> Value {
    tracing::warn!(
        session_id = %session_id,
        query,
        %error,
        retry_budget_ms = super::activation::DISPATCH_RECHECK_BUDGET.as_millis() as u64,
        "continuation eligibility query failed; requesting listener recheck"
    );
    if let Some(queue) = cfg.session_manager.v2_queue_for(session_id) {
        queue.request_recheck();
    }
    if recovery_origin {
        mark_recovery_launch_failed(cfg, session_id);
    }
    Value::Null
}

#[cfg(test)]
#[path = "prompt_dispatch_admission_gate_test.rs"]
pub(crate) mod admission_gate;
