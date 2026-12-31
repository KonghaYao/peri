//! 唯一执行体：claim → 发布 slot → begin → prompt → terminal。
//!
//! 任务只持有执行所需的句柄（store、停止令牌、runtime、文本、turn 身份），
//! 不持有服务对象的借用，因此可以从受管任务或 Rivet `wait_until` 中运行。
//! `claim_turn` 的持久 CAS 与内存 slot 发布在同一个 `TurnGate.admission` 内
//! 完成（与取消串行），loser 不 prompt、不写第二条终态。

use std::sync::Arc;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::*;

/// Keep the safety net alive when `finish_turn` deferred the close to a steer.
/// The retry runs detached, so cancelling the prompt future cannot drop the
/// only closer of the turn. It first waits one grace period for a continuation
/// terminal, so a steer that already took over is not pre-empted.
fn arm_deferred_close(runtime: &Arc<SessionRuntime>, request_id: &str, outcome: TurnOutcome) {
    if runtime.log.active_turn().as_deref() != Some(request_id) {
        return;
    }
    let runtime = Arc::clone(runtime);
    let request_id = request_id.to_owned();
    tokio::spawn(async move {
        runtime
            .log
            .close_lost_turn_after_grace(&request_id, outcome, STEER_CONTINUATION_TIMEOUT)
            .await;
    });
}

/// 正常退出释放 slot；future 被丢弃时，由结算任务持有 slot 直到终态写入。
struct TurnLease {
    runtime: Arc<SessionRuntime>,
    request_id: String,
    turn_id: String,
    finished: bool,
}

impl Drop for TurnLease {
    fn drop(&mut self) {
        if self.finished {
            self.runtime.gate.clear_if(&self.request_id);
            return;
        }
        let runtime = Arc::clone(&self.runtime);
        let request_id = std::mem::take(&mut self.request_id);
        let turn_id = std::mem::take(&mut self.turn_id);
        // 停止新的 ACP 派发；已收到的终态仍由 ItemLog 与中止结算仲裁。
        runtime.child.close_admission();
        tokio::spawn(async move {
            if let Err(error) = runtime.log.interrupt_turn(&request_id, &turn_id).await {
                tracing::error!(logical_id = runtime.log.logical_id(), %turn_id, %error, "swarm turn abort settlement failed");
            }
            // 中止结算期间宿主可能已被替换；旧 lease 只清自己的目标。
            runtime.gate.clear_if(&request_id);
        });
    }
}

/// `turn.error` of a reserved turn whose runner could not start.
pub(super) const TURN_NOT_STARTED_MESSAGE: &str = "the turn was accepted but could not start";

/// 一次已受理、待执行的 turn。
pub(crate) struct TurnJob {
    store: Arc<dyn SwarmStore>,
    actor_stop: CancellationToken,
    runtime: Arc<SessionRuntime>,
    text: String,
    turn_id: String,
    input_id: Option<String>,
    vault_hold: Option<Arc<VaultHold>>,
    completion: Option<oneshot::Sender<Result<(), SwarmError>>>,
    host_lease: Option<Arc<dyn Send + Sync>>,
}

/// Identity and behavior of one accepted turn.
pub(crate) struct TurnJobSpec {
    pub(crate) text: String,
    pub(crate) turn_id: String,
    pub(crate) input_id: Option<String>,
    pub(crate) vault_hold: Option<Arc<VaultHold>>,
}

impl TurnJob {
    pub(crate) fn new(
        store: Arc<dyn SwarmStore>,
        actor_stop: CancellationToken,
        runtime: Arc<SessionRuntime>,
        spec: TurnJobSpec,
    ) -> Self {
        Self {
            store,
            actor_stop,
            runtime,
            text: spec.text,
            turn_id: spec.turn_id,
            input_id: spec.input_id,
            vault_hold: spec.vault_hold,
            completion: None,
            host_lease: None,
        }
    }

    #[cfg(feature = "rivet")]
    pub(crate) fn with_host_lease(mut self, lease: impl Send + Sync + 'static) -> Self {
        self.host_lease = Some(Arc::new(lease));
        self
    }

    pub(crate) fn with_completion(
        mut self,
        sender: oneshot::Sender<Result<(), SwarmError>>,
    ) -> Self {
        self.completion = Some(sender);
        self
    }

    /// 运行并把结果交给等待者；没有等待者时只记录失败。
    pub(crate) async fn run(mut self) {
        let completion = self.completion.take();
        let logical_id = self.runtime.log.logical_id().to_owned();
        let turn_id = self.turn_id.clone();
        let result = self.execute().await;
        match completion {
            Some(sender) => {
                let _ = sender.send(result);
            }
            None => {
                if let Err(error) = result {
                    tracing::warn!(
                        logical_id = %logical_id,
                        turn_id = %turn_id,
                        error = %error,
                        "accepted swarm turn failed; the stream carries the terminal"
                    );
                }
            }
        }
    }

    /// 同步首轮路径：直接返回执行结果，不发送完成通知。
    pub(crate) async fn run_inline(self) -> Result<(), SwarmError> {
        self.execute().await
    }

    async fn execute(self) -> Result<(), SwarmError> {
        let Self {
            store,
            actor_stop,
            runtime,
            text,
            turn_id,
            input_id,
            vault_hold,
            host_lease,
            ..
        } = self;
        if !runtime.owns_vault_hold(vault_hold.as_deref()) {
            // The hold that acceptance used is gone, so this runner can never
            // start. Close the queued reservation and the receipt here: Vault
            // sessions are skipped by the startup scan and the read-side
            // reconciliation, so nothing else would ever settle them.
            runtime
                .log
                .fail_unstarted_turn(&turn_id, TURN_NOT_STARTED_MESSAGE)
                .await;
            note_input_state(
                store.as_ref(),
                &runtime,
                input_id.as_deref(),
                InputState::Failed,
            )
            .await;
            return Err(crate::actor::vault_mount::runtime_unavailable());
        }
        let _vault_hold = vault_hold;
        let request_id = Uuid::now_v7().to_string();
        let started_at = peri_time::now_utc_rfc3339();
        let admission = runtime.gate.admission().lock().await;
        {
            // Every executable job owns one durable reservation. No caller
            // can opt out of the CAS, including synchronous create.
            {
                let started_unix = crate::domain::official::unix_now();
                let claim = match store
                    .swarm_claim_turn(runtime.log.logical_id(), &turn_id, started_unix)
                    .await
                {
                    Ok(claim) => claim,
                    Err(error) => {
                        // A lost response may hide a committed claim. Do not
                        // replay it. Release our local reservation so the next
                        // reconciliation can settle the durable fact.
                        runtime.log.abandon_unstarted_turn(&turn_id);
                        return Err(store_failure("claim_turn", error));
                    }
                };
                match claim {
                    TurnClaim::Claimed => {}
                    // Another runner owns this turn or it already reached a
                    // terminal. Exit without prompting or writing a terminal.
                    TurnClaim::AlreadyRunning | TurnClaim::Finished(_) => {
                        runtime.log.abandon_unstarted_turn(&turn_id);
                        return Ok(());
                    }
                    TurnClaim::Missing => {
                        runtime.log.abandon_unstarted_turn(&turn_id);
                        note_input_state(
                            store.as_ref(),
                            &runtime,
                            input_id.as_deref(),
                            InputState::Failed,
                        )
                        .await;
                        return Err(SwarmError::new(
                            ErrorKind::Unavailable,
                            ErrorCode::QueueUnavailable,
                            "the accepted turn has no reservation and cannot be started",
                        )
                        .with_details(json!({
                            "operation": "claim_turn",
                            "turnId": turn_id,
                            "receipt": "failed",
                        })));
                    }
                }
            }
            if runtime.is_running() {
                // Acceptance reserved this turn; a competing owner means it can
                // never start, so close the reservation instead of leaving an
                // open row behind.
                runtime
                    .log
                    .fail_unstarted_turn(&turn_id, TURN_NOT_STARTED_MESSAGE)
                    .await;
                note_input_state(
                    store.as_ref(),
                    &runtime,
                    input_id.as_deref(),
                    InputState::Failed,
                )
                .await;
                return Err(SwarmError::turn_in_progress());
            }
            runtime.gate.publish(TurnSlot {
                request_id: request_id.clone(),
                started_at,
                steer_holds: Vec::new(),
            });
        }
        // From here on the lease is the only writer of the slot terminal.
        let mut lease = TurnLease {
            runtime: Arc::clone(&runtime),
            request_id: request_id.clone(),
            turn_id: turn_id.clone(),
            finished: false,
        };
        // A new attempt replaces the previous turn's background snapshot: the
        // host starts reporting its own tasks from a clean slate.
        runtime.set_pending_background(0);
        if let Err(error) = runtime.log.begin_turn(&request_id, &turn_id).await {
            // Execution cannot start, so the reservation written at acceptance
            // must not stay open for a stream that can never terminate it.
            runtime
                .log
                .fail_unstarted_turn(&turn_id, TURN_NOT_STARTED_MESSAGE)
                .await;
            note_input_state(
                store.as_ref(),
                &runtime,
                input_id.as_deref(),
                InputState::Failed,
            )
            .await;
            lease.finished = true;
            return Err(error);
        }
        // The receipt now names its execution: later failures belong to the
        // turn terminal, not to the input.
        note_input_state(
            store.as_ref(),
            &runtime,
            input_id.as_deref(),
            InputState::HandedOff,
        )
        .await;
        let result = tokio::select! {
            biased;
            _ = actor_stop.cancelled() => {
                runtime.child.close_admission();
                runtime.log.interrupt_turn(&request_id, &turn_id).await?;
                Err(SwarmError::upstream_unavailable("turn_interrupted"))
            }
            _ = runtime.wait_vault_loss() => {
                let (error, outcome) = vault_sessions::vault_turn_failure();
                let _ = runtime.child.shutdown().await;
                runtime.log.finish_turn(&request_id, outcome).await;
                Err(error)
            }
            result = async {
                // A published slot precedes the durable begin and receipt
                // updates. Serialize cancellation through the first prompt
                // poll so a slow database cannot let session/cancel overtake
                // the request. The model response never holds admission.
                let mut prompt = std::pin::pin!(Self::prompt_turn(&runtime, &text, &request_id));
                let initial = futures::poll!(prompt.as_mut());
                drop(admission);
                let result = match initial {
                    std::task::Poll::Ready(result) => result,
                    std::task::Poll::Pending => prompt.await,
                };
                // prompt 的兜底可能把终态留给 steer；slot 和 actor 保活不能先释放。
                runtime.log.await_turn_closed(&request_id).await;
                result
            } => result,
        };
        if let Some(awake) = host_lease {
            // A waiting Turn releases its slot, and cancelling a Turn can leave
            // independent children running. Both can outlive the action.
            runtime.child.retain_task_host(&awake);
            runtime.log.retain_open_turn(&turn_id, awake);
        }
        lease.finished = true;
        result
    }

    async fn prompt_turn(
        runtime: &Arc<SessionRuntime>,
        text: &str,
        request_id: &str,
    ) -> Result<(), SwarmError> {
        match runtime.child.prompt(text, request_id).await {
            Ok(reply) => {
                // Subagents and other host-owned work can outlive the turn;
                // retirement must see the host's last snapshot (P4 sleep).
                runtime.set_pending_background(reply.pending_tasks);
                let steered = runtime.log.steer_pending();
                // A steer cancels this attempt on purpose and the host continues
                // the turn as a queued run; that run owns the terminal now, so
                // the turn slot stays occupied until it reports one.
                if steered
                    && !runtime
                        .log
                        .wait_turn_closed(request_id, STEER_CONTINUATION_TIMEOUT)
                        .await
                {
                    tracing::warn!(
                        logical_id = %runtime.log.logical_id(),
                        request_id = %request_id,
                        "steer continuation reported no terminal; closing the turn"
                    );
                    // A steered attempt that was cancelled reports no stop
                    // reason; leaving the turn open would reject every later
                    // input with `turn_in_progress`, so close it the same way
                    // the unsteered timeout does.
                    let outcome = match reply.stop_reason.clone() {
                        Some(stop_reason) => TurnOutcome::Completed(stop_reason),
                        None => TurnOutcome::Failed {
                            code: -32603,
                            message: "steer continuation reported no terminal".to_owned(),
                        },
                    };
                    // Arm the detached closer before the first
                    // `finish_turn().await`: if `settle` is dropped with this
                    // future, the turn still has a closer. The task waits for a
                    // continuation terminal first and only force-closes after
                    // its grace.
                    arm_deferred_close(runtime, request_id, outcome.clone());
                    runtime.log.finish_turn(request_id, outcome).await;
                } else if !steered {
                    // The prompt reply is **not** the turn terminal:
                    // an idle `session/update`, ingested in item order, is.
                    // Closing on the reply flushed live streams as
                    // `complete:true` while the session's items were still
                    // queued, then discarded the real terminal as late and left
                    // the session `in_progress` forever. Wait for the reader's
                    // terminal; only a lost one trips the safety net.
                    tracing::debug!(
                        logical_id = %runtime.log.logical_id(),
                        request_id = %request_id,
                        stop_reason = ?reply.stop_reason,
                        pending_tasks = reply.pending_tasks,
                        "_peri/attempt replied; waiting for the turn terminal"
                    );
                    if !runtime
                        .log
                        .wait_turn_closed(request_id, ATTEMPT_REPLY_TERMINAL_TIMEOUT)
                        .await
                    {
                        tracing::warn!(
                            logical_id = %runtime.log.logical_id(),
                            request_id = %request_id,
                            "agent turn reported no terminal"
                        );
                        let outcome = TurnOutcome::Failed {
                            code: -32603,
                            message: "agent turn reported no terminal".to_owned(),
                        };
                        // Arm before the cancellable close, same as the steer
                        // path above.
                        arm_deferred_close(runtime, request_id, outcome.clone());
                        runtime.log.finish_turn(request_id, outcome).await;
                    }
                }
                if reply.pending_tasks > 0 {
                    tracing::debug!(
                        logical_id = %runtime.log.logical_id(),
                        pending_tasks = reply.pending_tasks,
                        "swarm turn finished with pending background tasks"
                    );
                }
                Ok(())
            }
            Err(error) => {
                if runtime.vault.is_some() {
                    let (failure, outcome) = vault_sessions::vault_turn_failure();
                    runtime.log.finish_turn(request_id, outcome).await;
                    return Err(failure);
                }
                let (code, message) = match &error {
                    ChildError::Rpc { code, message } => (*code, message.clone()),
                    ChildError::ProviderUnavailable(_) => (
                        -32603,
                        "no LLM provider is configured for this deployment".to_owned(),
                    ),
                    ChildError::Local(_) => (-32603, "agent runtime failed locally".to_owned()),
                    ChildError::Closed => (-32603, "agent transport is closed".to_owned()),
                };
                let outcome = TurnOutcome::Failed { code, message };
                // Arm before the cancellable close: a steer may defer this
                // terminal, and dropping the prompt future must not drop the
                // only closer of the turn.
                arm_deferred_close(runtime, request_id, outcome.clone());
                runtime.log.finish_turn(request_id, outcome).await;
                Err(child_error(error))
            }
        }
    }
}

/// Advance one receipt, logging a store failure instead of failing the turn.
///
/// The turn row is the authoritative execution fact; a receipt projection that
/// could not follow must not abort a prompt that is otherwise durable.
pub(super) async fn note_input_state(
    store: &dyn SwarmStore,
    runtime: &SessionRuntime,
    input_id: Option<&str>,
    state: InputState,
) {
    let Some(input_id) = input_id else {
        return;
    };
    let logical_id = runtime.log.logical_id();
    match store
        .swarm_set_input_state(logical_id, input_id, state)
        .await
    {
        Ok(true) => {}
        Ok(false) => tracing::debug!(
            logical_id,
            input_id,
            state = state.as_str(),
            "swarm input receipt disappeared before its state could advance"
        ),
        Err(error) => tracing::warn!(
            logical_id,
            input_id,
            state = state.as_str(),
            error = %error,
            "swarm input receipt state was not persisted"
        ),
    }
}
