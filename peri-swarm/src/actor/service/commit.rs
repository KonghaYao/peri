//! 受理提交：收据是不可撤销的提交点。
//!
//! 提交之前只做可撤销的检查；`put_input` 成功后，本任务负责补写用户条目、turn
//! 预留并移交给执行者。任何后续失败只把收据标为 `failed`，绝不删除收据、追加
//! 第二条用户条目或重新发送输入（D1/D5）。任务在 `admission` 释放之后才 handoff，
//! 否则执行者 claim 时的准入会与提交互相等待。

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use super::activity::ActivityLease;
use super::handoff::TurnHandoff;
use super::turn_job::{note_input_state, TurnJob, TURN_NOT_STARTED_MESSAGE};
use super::*;
use crate::domain::{Disposition, ErrorCode, ErrorKind, InputKind, InputState, TurnStatus};

/// 提交前的可撤销准备结果。
pub(crate) struct PreparedInput {
    pub(crate) logical_id: LogicalId,
    pub(crate) submission: InputSubmission,
    pub(crate) fingerprint: String,
    pub(crate) runtime: Option<Arc<SessionRuntime>>,
    pub(crate) admission: Option<OwnedMutexGuard<()>>,
    pub(crate) vault: Option<crate::actor::vault_mount::VaultLive>,
    pub(crate) cancel_target: Option<String>,
    /// 内部首轮键不写进公开 user item；普通输入保留 `inputId`。
    pub(crate) expose_input_id: bool,
    /// 同步首轮/`submit_input` 等终态；`POST /events` 只等提交。
    pub(crate) wait_terminal: bool,
}

/// 提交任务本身。
pub(crate) struct CommitJob {
    store: Arc<dyn SwarmStore>,
    actor_stop: CancellationToken,
    handoff: Arc<dyn TurnHandoff>,
    prepared: PreparedInput,
    _inflight: InflightGuard,
    /// Keeps the host generation "active" for the whole commit window (P4).
    _activity: Option<ActivityLease>,
}

impl CommitJob {
    pub(crate) fn new(
        store: Arc<dyn SwarmStore>,
        actor_stop: CancellationToken,
        handoff: Arc<dyn TurnHandoff>,
        prepared: PreparedInput,
        inflight: InflightGuard,
        activity: Option<ActivityLease>,
    ) -> Self {
        Self {
            store,
            actor_stop,
            handoff,
            prepared,
            _inflight: inflight,
            _activity: activity,
        }
    }

    pub(crate) async fn run(self) -> Result<InputOutcome, SwarmError> {
        let Self {
            store,
            actor_stop,
            handoff,
            mut prepared,
            _inflight,
            _activity,
        } = self;
        let store_ref = store.as_ref();
        let (disposition, vault_hold) = AcpSwarmService::put_input(
            store_ref,
            &prepared.logical_id,
            &prepared.submission,
            &prepared.fingerprint,
            prepared.vault.as_ref(),
        )
        .await?;
        // 取消收据属于受理它的宿主代次：目标已被替换时 note 只清理旧条目。
        if let (Some(target), Some(runtime)) =
            (prepared.cancel_target.as_deref(), prepared.runtime.as_ref())
        {
            runtime
                .gate
                .note_cancel(&prepared.submission.input_id, target);
        }
        if disposition == Disposition::Existing {
            drop(prepared.admission.take());
            return AcpSwarmService::input_outcome(
                store_ref,
                &prepared.logical_id,
                &prepared.submission,
                disposition,
            )
            .await;
        }

        let Some(runtime) = prepared
            .runtime
            .clone()
            .filter(|_| prepared.submission.kind == InputKind::User)
        else {
            let outcome = AcpSwarmService::input_outcome(
                store_ref,
                &prepared.logical_id,
                &prepared.submission,
                disposition,
            )
            .await?;
            drop(prepared.admission.take());
            return Ok(outcome);
        };
        let text = prepared.submission.effective_text();
        let expected_turn_id = crate::domain::turn_id_for_input(&prepared.submission.input_id);
        let item = if prepared.expose_input_id {
            runtime
                .log
                .record_user_input(Some(&prepared.submission.input_id), &text)
                .await
        } else {
            runtime
                .log
                .record_initial_input(&prepared.submission.input_id, &text)
                .await
        };
        let (_, item_id) = match item {
            Ok(item) => item,
            Err(error) => {
                runtime.log.abandon_unstarted_turn(&expected_turn_id);
                note_input_state(
                    store_ref,
                    &runtime,
                    Some(&prepared.submission.input_id),
                    InputState::Failed,
                )
                .await;
                drop(prepared.admission.take());
                tracing::warn!(
                    logical_id = runtime.log.logical_id(),
                    error = %error,
                    "swarm user item could not be persisted; the input is recorded as failed"
                );
                return Err(SwarmError::new(
                    ErrorKind::Unavailable,
                    ErrorCode::QueueUnavailable,
                    "the user item could not be persisted; this input is recorded as failed and must be resubmitted with a new key",
                )
                .with_details(json!({
                    "operation": "record_user_input",
                    "inputId": prepared.submission.input_id,
                    "receipt": "failed",
                })));
            }
        };
        let turn_id = turn_id_for_item(&item_id);
        debug_assert_eq!(
            turn_id, expected_turn_id,
            "the reservation and the user item must name the same turn"
        );
        let created_at = runtime
            .log
            .accepted_turn_created_at()
            .unwrap_or_else(crate::domain::official::unix_now);
        let reservation = SwarmTurnRow {
            logical_id: runtime.log.logical_id().to_owned(),
            turn_id: turn_id.clone(),
            status: TurnStatus::Queued,
            created_at,
            started_at: None,
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        };
        let mut attempt = 0u32;
        let reserved = loop {
            attempt += 1;
            match store.swarm_reserve_turn(reservation.clone()).await {
                Ok(reservation) => break reservation,
                Err(error) if attempt < 3 => {
                    tracing::warn!(
                        logical_id = runtime.log.logical_id(),
                        input_id = prepared.submission.input_id,
                        attempt,
                        error = %error,
                        "swarm turn reservation failed; retrying"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(50) * attempt).await;
                }
                Err(error) => {
                    tracing::error!(
                        logical_id = runtime.log.logical_id(),
                        turn_id,
                        error = %error,
                        "swarm turn reservation could not be persisted; the input is recorded as failed"
                    );
                    runtime.log.abandon_unstarted_turn(&turn_id);
                    note_input_state(
                        store_ref,
                        &runtime,
                        Some(&prepared.submission.input_id),
                        InputState::Failed,
                    )
                    .await;
                    drop(prepared.admission.take());
                    return Err(SwarmError::new(
                        ErrorKind::Unavailable,
                        ErrorCode::QueueUnavailable,
                        "the turn reservation could not be persisted; this input is recorded as failed and must be resubmitted with a new key",
                    )
                    .with_details(json!({
                        "operation": "reserve_turn",
                        "inputId": prepared.submission.input_id,
                        "receipt": "failed",
                    })));
                }
            }
        };
        match reserved {
            // This commit inserted the receipt. A lost reservation reply can
            // make its own retry observe an existing queued row. Hand it off
            // and let the runner's durable claim choose the only prompt.
            TurnReservation::Inserted | TurnReservation::Existing(TurnStatus::Queued) => {}
            TurnReservation::Existing(_) => {
                // Already claimed or terminal. Drop only our pending item so
                // the local gate cannot remain occupied by a phantom turn.
                runtime.log.abandon_unstarted_turn(&turn_id);
                let outcome = AcpSwarmService::input_outcome(
                    store_ref,
                    &prepared.logical_id,
                    &prepared.submission,
                    disposition,
                )
                .await?;
                drop(prepared.admission.take());
                return Ok(outcome);
            }
        }

        // The 202 reports the user item's seq, so the outcome is read after the
        // commit writes and before the model starts. This read is not part of
        // execution: a failure must close the reserved turn explicitly instead
        // of leaving it queued with no executor (and a later same-key retry
        // returning 202 existing).
        let outcome = match AcpSwarmService::input_outcome(
            store_ref,
            &prepared.logical_id,
            &prepared.submission,
            disposition,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(_) => {
                runtime
                    .log
                    .fail_unstarted_turn(&turn_id, TURN_NOT_STARTED_MESSAGE)
                    .await;
                note_input_state(
                    store_ref,
                    &runtime,
                    Some(&prepared.submission.input_id),
                    InputState::Failed,
                )
                .await;
                drop(prepared.admission.take());
                return Err(SwarmError::new(
                    ErrorKind::Unavailable,
                    ErrorCode::QueueUnavailable,
                    "the committed input could not record its response; this input is recorded as failed and must be resubmitted with a new key",
                )
                .with_details(json!({
                    "operation": "input_outcome",
                    "inputId": prepared.submission.input_id,
                    "receipt": "failed",
                })));
            }
        };
        // The turn job takes the same admission to claim and publish its slot;
        // handing off while still holding it would deadlock.
        drop(prepared.admission.take());
        let job = TurnJob::new(
            store,
            actor_stop,
            runtime,
            super::turn_job::TurnJobSpec {
                text,
                turn_id,
                input_id: Some(prepared.submission.input_id.clone()),
                vault_hold,
            },
        );
        if prepared.wait_terminal {
            handoff.run(job).await?;
        } else {
            handoff.hand_off(job);
        }
        Ok(outcome)
    }
}

/// Remove the in-flight marker when the commit task ends.
pub(crate) struct InflightGuard {
    key: String,
    set: Arc<Mutex<HashSet<String>>>,
}

impl InflightGuard {
    pub(crate) fn mark(set: Arc<Mutex<HashSet<String>>>, key: String) -> Self {
        set.lock().insert(key.clone());
        Self { key, set }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.set.lock().remove(&self.key);
    }
}

/// 同一进程内是否仍有一个 commit 在写这条收据。
pub(crate) fn is_inflight(set: &Mutex<HashSet<String>>, logical_id: &str, input_id: &str) -> bool {
    set.lock().contains(&inflight_key(logical_id, input_id))
}

pub(crate) fn inflight_key(logical_id: &str, input_id: &str) -> String {
    format!("{logical_id}\u{0}{input_id}")
}
