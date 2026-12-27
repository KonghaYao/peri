//! Session actor 对 [`SessionCommands`] 的实现。

use super::*;
use crate::domain::GapReason;

/// Bound for the shared close rule; delete's stop paths carry their own
/// internal timeouts, and `Delete` never waits for task settlement.
const DELETE_STOP_GRACE: Duration = Duration::from_secs(5);

#[async_trait]
impl SessionCommands for AcpSwarmService {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        self.create_session_command(command, None).await
    }

    async fn get_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        self.view_by_id(logical_id).await
    }

    /// The list overlay input: a recovering host or a pending approval lives in
    /// the live runtime, not in the row.
    async fn live_overlay(
        &self,
        logical_id: &LogicalId,
    ) -> Result<Option<crate::service::SessionOverlay>, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        let Some(runtime) = self.slot_for(logical_id) else {
            return Ok(None);
        };
        let recovering = runtime.child.recovering();
        // Make the persisted approval facts catch up with the host deadline
        // before the snapshot is read.
        runtime.log.settle_expired_approvals().await?;
        Ok(Some(crate::service::SessionOverlay {
            recovering,
            required_actions: runtime.log.required_actions(),
        }))
    }

    async fn update_session(
        &self,
        logical_id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        let _structure = self.structure.lock().await;
        self.confirm_pending_stop(logical_id).await?;
        // #732: settle a stale open turn this process cannot own before the
        // resume-required gate; a failure that only lost its terminal write must
        // not block updates forever. A live turn is untouched (the slot check
        // follows).
        self.reconcile_ownerless_turns(logical_id).await?;
        let row = self.require_row(logical_id).await?;
        // Same admission rule as `accept_input`: a running or accepted turn
        // owns the session. Holding the per-session admission lock across the
        // store write keeps a concurrent accept from starting a turn between
        // the check and the update.
        let runtime = self.slot_for(logical_id);
        let _admission = match runtime.as_ref() {
            Some(runtime) => Some(runtime.gate.admission().lock().await),
            None => None,
        };
        if let Some(error) = runtime
            .as_ref()
            .and_then(|runtime| mutation_blocked(runtime, logical_id))
        {
            return Err(error);
        }
        self.require_vault_owner(&row).await?;
        if crate::service::persisted_turn_resume_required(self.store.as_ref(), &row).await? {
            // The live host is gone but the durable row still owns an open
            // turn: mutating it would silently discard that turn, and the
            // existing recovery path answers `session_resume_required`.
            return Err(SwarmError::upstream_unavailable("session_resume_required"));
        }
        let model = match command.model.as_deref() {
            Some(requested) => {
                if requested.trim().is_empty() {
                    return Err(SwarmError::invalid_input("model must not be empty")
                        .with_details(json!({ "field": "agent.model" })));
                }
                self.resolve_model(Some(requested))?
            }
            None => None,
        };
        let host_changes = command.changes_host();
        let metadata = command.metadata_patch();
        let prompt_cache_options = command.prompt_cache_patch();
        let patch = SwarmSessionPatch {
            logical_id: logical_id.as_str().to_owned(),
            model,
            mcp_tools: command.mcp_tools,
            metadata,
            prompt_cache_options,
            last_activity_at: Some(peri_time::now_utc_rfc3339()),
        };
        self.patch_session_with_vaults(
            &row,
            logical_id,
            runtime.as_ref(),
            patch,
            &command.vault_ids,
            host_changes,
        )
        .await?;
        if host_changes && !is_vault_session(&row) {
            // `model` and `mcpServers` are fixed at `session/new`; keep the
            // stored row as the authority and let the next interaction
            // reattach with the new values. Keeping the old host would report a
            // configuration the next turn does not use. The hub is retained:
            // subscribers follow the replacement unless the next attach fails
            // or the session is removed (S3 gap semantics).
            if let Some(shutdown) = self.shutdown_for_replacement(logical_id).await {
                if let Some(reason) =
                    super::retirement::first_incomplete_report(std::slice::from_ref(&shutdown))
                {
                    return Err(super::retirement::stop_unconfirmed_error(
                        logical_id, None, reason,
                    ));
                }
                tracing::info!(
                    logical_id = logical_id.as_str(),
                    report = shutdown.report,
                    "swarm host replaced after a session update"
                );
            }
        }
        // The final projection runs the read-side reconciliation, which needs
        // this session's admission itself. All mutation checks are done, so the
        // lock was only held to keep an accept from opening a turn during them.
        drop(_admission);
        self.view_by_id(logical_id).await
    }

    async fn delete_session(&self, logical_id: &LogicalId) -> Result<(), SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        let _structure = self.structure.lock().await;
        self.confirm_pending_stop(logical_id).await?;
        // Same stale-turn reconciliation as `update_session` (#732).
        self.reconcile_ownerless_turns(logical_id).await?;
        let row = self.require_row(logical_id).await?;
        let runtime = self.slot_for(logical_id);
        let _admission = match runtime.as_ref() {
            Some(runtime) => Some(runtime.gate.admission().lock().await),
            None => None,
        };
        if let Some(error) = runtime
            .as_ref()
            .and_then(|runtime| mutation_blocked(runtime, logical_id))
        {
            return Err(error);
        }
        self.require_vault_owner(&row).await?;
        if crate::service::persisted_turn_resume_required(self.store.as_ref(), &row).await? {
            // No live host owns this row, but its durable turn is still open;
            // deleting it would erase an interrupted turn the resume path is
            // meant to surface.
            return Err(SwarmError::upstream_unavailable("session_resume_required"));
        }
        let dedicated = is_vault_session(&row);
        // Captured before the delete transaction: if the stop below fails, the
        // session row (and with it the binding) is already gone, and this row
        // is the only proof of the environment's identity. A read failure is
        // not fatal here; the post-delete recheck still decides whether to
        // stop.
        let hosted_binding = match (&row.environment.kind, row.environment.id.as_deref()) {
            (EnvironmentKind::OpenAiHosted, Some(environment_id)) if !dedicated => self
                .store
                .swarm_get_binding(environment_id)
                .await
                .ok()
                .flatten(),
            _ => None,
        };
        if dedicated {
            self.close_vault_session(&row, runtime.as_ref()).await?;
        } else {
            self.store
                .swarm_delete_session(logical_id.as_str())
                .await
                .map_err(|error| store_failure("delete_session", error))?;
        }
        let EnvironmentRef { kind, id } = row.environment;
        // Every reason goes through the shared close rule; a Vault row was
        // already fenced by `close_vault_session`, so the ordinary stop has
        // nothing left to do.
        let outcome = self
            .close_generation(
                logical_id,
                super::retirement::RetirementReason::Delete,
                DELETE_STOP_GRACE,
            )
            .await?;
        match outcome {
            super::retirement::RetirementOutcome::Retired { reports } => {
                for report in reports {
                    tracing::info!(
                        logical_id = logical_id.as_str(),
                        report = report.report,
                        complete = report.complete,
                        "swarm host stopped by session delete"
                    );
                }
            }
            super::retirement::RetirementOutcome::Blocked(blockers) => {
                // The API rejected an open/running turn above; reaching here
                // means a concurrent acceptance won the race after the row was
                // removed. Keep this generation addressable instead of
                // publishing a second executor.
                return Err(super::retirement::delete_blocked_error(
                    logical_id, &blockers,
                ));
            }
            super::retirement::RetirementOutcome::StopUnconfirmed { reports, .. } => {
                // No subscriber can follow a deleted session; end the stream
                // generation before reporting the unconfirmed stop.
                self.end_hub(logical_id.as_str(), GapReason::Deleted);
                if let (false, EnvironmentKind::OpenAiHosted, Some(environment_id)) =
                    (dedicated, kind, id.as_deref())
                {
                    // The session row is gone; keep the pre-delete binding as
                    // the only addressable proof so a retry can stop the
                    // environment instead of leaking it.
                    let retained = retain_pending_environment(
                        self.store.as_ref(),
                        hosted_binding,
                        environment_id,
                    )
                    .await;
                    tracing::warn!(
                        logical_id = logical_id.as_str(),
                        environment_id,
                        retained_binding = retained,
                        "session deleted but its host stop is unconfirmed; the generation stays blocked"
                    );
                }
                let report = super::retirement::first_incomplete_report(&reports)
                    .unwrap_or("vault_stop_unconfirmed");
                return Err(super::retirement::stop_unconfirmed_error(
                    logical_id, None, report,
                ));
            }
        }
        // 订阅先收到明确的终止原因：删除后不得再等一个不会出现的帧。
        self.end_hub(logical_id.as_str(), GapReason::Deleted);
        // A same-key rebuild is a new generation: it must not inherit this
        // generation's recovered row or its one-shot settlement decision.
        self.reset_activation().await;
        if let (false, EnvironmentKind::OpenAiHosted, Some(environment_id), Some(client)) =
            (dedicated, kind, id.as_deref(), &self.config.sandbox)
        {
            // The delete transaction removes an unreferenced binding and
            // reassigns a shared one to a surviving session. A binding still
            // present under this `logical_id` can only come from a concurrent
            // same-id replacement create (its UPSERT overwrote the owner), so
            // the environment is live again and must not be stopped. Only a
            // confirmed absent binding means the last reference is gone.
            match self.store.swarm_get_binding(environment_id).await {
                Ok(None) => {
                    if let Err(error) = client.close_with_retry(environment_id).await {
                        error.warn("delete_session", Some(environment_id));
                        let retained = retain_pending_environment(
                            self.store.as_ref(),
                            hosted_binding,
                            environment_id,
                        )
                        .await;
                        tracing::warn!(
                            event = "sandbox_stop_pending",
                            logical_id = logical_id.as_str(),
                            environment_id,
                            retained_binding = retained,
                            "session deleted but its sandbox stop is still pending; the environment stays addressable and idle sweep remains the last resort"
                        );
                        // The session receipt is already a fact, but a 200
                        // would claim the environment was released. Report the
                        // two facts separately: the recoverable stop failure
                        // names the retained environment the caller can retry.
                        return Err(SwarmError::new(
                            ErrorKind::Unavailable,
                            ErrorCode::SandboxBridgeUnavailable,
                            "session deleted, but its sandbox stop is still pending; the environment was retained for retry",
                        )
                        .with_details(json!({
                            "operation": "delete_session",
                            "environment_id": environment_id,
                            "sandbox_stop": "pending",
                            "retry_with": "delete_environment",
                        })));
                    }
                }
                Ok(Some(_)) => {}
                Err(error) => tracing::warn!(
                    logical_id = logical_id.as_str(),
                    error = %error,
                    "could not recheck the binding after session deletion; sandbox not stopped"
                ),
            }
        }
        Ok(())
    }

    async fn list_turns(
        &self,
        logical_id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        // Same retry point as `sessions.retrieve`: a terminal that could not be
        // persisted must not stay open forever (#732).
        self.reconcile_ownerless_turns(logical_id).await?;
        self.require_row(logical_id).await?;
        crate::service::list_turns_from_store(self.store.as_ref(), logical_id.as_str(), &window)
            .await
    }

    async fn get_turn(
        &self,
        logical_id: &LogicalId,
        turn_id: &str,
    ) -> Result<OfficialTurn, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        self.reconcile_ownerless_turns(logical_id).await?;
        self.require_row(logical_id).await?;
        crate::service::get_turn_from_store(self.store.as_ref(), logical_id.as_str(), turn_id).await
    }

    async fn list_subagents(
        &self,
        logical_id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        let row = self.require_row(logical_id).await?;
        let records = self
            .subagent_records(logical_id, &row.root_session_id)
            .await?;
        crate::service::subagents::subagent_page(
            records,
            logical_id.as_str(),
            &row.root_session_id,
            &window,
        )
    }

    async fn read_history(
        &self,
        id: &LogicalId,
        query: crate::domain::HistoryQuery,
    ) -> Result<crate::domain::HistoryPage, SwarmError> {
        use crate::domain::{HistoryPage, HistoryQuery, SubagentQuery};
        self.ensure_key(id.as_str())?;
        self.activate().await?;
        let root = self.require_row(id).await?.root_session_id;
        let result = match query {
            HistoryQuery::RootTurnItems { turn_id, window } => {
                self.reconcile_ownerless_turns(id).await?;
                let page = crate::service::official_items::turn_item_page(
                    self.store.as_ref(),
                    id,
                    &turn_id,
                    &window,
                )
                .await?;
                HistoryPage::Items(page)
            }
            HistoryQuery::Subagent { subagent_id, query } => {
                let resources = self.subagent_resources(id).await?;
                let history =
                    history_from(resources.as_ref(), id.as_str(), &root, &subagent_id).await?;
                match query {
                    SubagentQuery::Items { turn_id, window } => {
                        HistoryPage::Items(history.items(turn_id.as_deref(), &window)?)
                    }
                    SubagentQuery::Turns(window) => HistoryPage::Turns(history.turns(&window)?),
                    SubagentQuery::Turn(turn_id) => {
                        HistoryPage::Turn(Box::new(history.turn(&turn_id)?))
                    }
                }
            }
        };
        // A concurrent delete/recreate can reuse the logical id during a multi-page read.
        if self.require_row(id).await?.root_session_id != root {
            return Err(SwarmError::unknown_agent(id.as_str()));
        }
        Ok(result)
    }

    async fn get_subagent(
        &self,
        logical_id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        let row = self.require_row(logical_id).await?;
        let records = self
            .subagent_records(logical_id, &row.root_session_id)
            .await?;
        crate::service::subagents::subagent_by_id(
            records,
            logical_id.as_str(),
            &row.root_session_id,
            subagent_id,
        )
    }

    async fn accept_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.accept_input_with(logical_id, submission, false).await
    }

    async fn submit_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        // Mini owns the host: wait for the turn terminal so a caller that uses
        // the convenience entry observes the same outcome as a synchronous
        // create. HTTP never uses this path (`POST /events` returns after the
        // commit), and the Cluster command port keeps "return = handed off".
        self.accept_input_with(logical_id, submission, true).await
    }

    async fn list_items(
        &self,
        logical_id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        self.require_row(logical_id).await?;
        if window.limit == 0 || window.limit > ItemsWindow::MAX_LIMIT {
            return Err(SwarmError::invalid_query("limit must be within 1..=500"));
        }
        let last_item_seq = self.last_seq(logical_id).await?;
        item_page(self.store.as_ref(), logical_id, window, last_item_seq).await
    }

    async fn subscribe(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        // Register the receiver before replay; an unknown session fails before
        // a stream generation is allocated.
        self.open_subscription(logical_id, start, RegisterMode::Existing)
            .await
    }

    async fn respond_required_action(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        decision: ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        AcpSwarmService::respond_required_action(self, logical_id, request_id, decision, input_id)
            .await
    }

    async fn open_stream(&self, logical_id: &LogicalId) -> Result<EventSubscription, SwarmError> {
        // Pre-subscribe deliberately registers without reading a row or
        // activating: `create_session` must not miss its first events, and a
        // budget/key failure must be reported before the create runs.
        self.open_subscription(logical_id, EventCursor::Tail, RegisterMode::PreSubscribe)
            .await
    }
}

/// 把 stop 失败的最后一个环境恢复成独立绑定，作为可重试状态。
///
/// 只改属主 sentinel：会话行已删除，身份字段必须保持原值，后续
/// `DELETE /v1/agents/environments/{id}` 才能按同一个 sandbox 停止并清理。
async fn retain_pending_environment(
    store: &dyn crate::store::SwarmStore,
    binding: Option<SwarmBindingRow>,
    environment_id: &str,
) -> bool {
    let Some(mut binding) = binding.filter(|binding| binding.logical_env_id == environment_id)
    else {
        return false;
    };
    binding.logical_id.clear();
    match store.swarm_put_binding(binding).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                environment_id,
                error = %error,
                "could not retain the environment binding after a failed sandbox stop"
            );
            false
        }
    }
}

impl AcpSwarmService {
    async fn accept_input_with(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
        wait_terminal: bool,
    ) -> Result<InputOutcome, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        self.activate().await?;
        self.settle_unstarted_turns(logical_id).await?;
        let row = self.require_row(logical_id).await?;
        if submission.is_empty() {
            return Err(SwarmError::empty_input());
        }
        let fingerprint = submission.fingerprint();
        let store = self.store.as_ref();

        // 幂等重放必须早于 `ensure_live`：接管中断会话会失败丢失的 turn，
        // 让一次重复受理产生持久化副作用（`actor_runtime_test` 的
        // `interrupted::*` 三条断言正是这个契约）。
        if let Some(outcome) = Self::existing_input(
            store,
            logical_id,
            &submission,
            &fingerprint,
            &self.inflight_commits,
        )
        .await?
        {
            // 已送达但宿主没在等待窗口内退出 slot 的取消：重放要重新下发，
            // 目标仍是受理时绑定的 turn（见 `accepted_cancels`）。
            if submission.is_cancel() {
                self.redeliver_cancel(logical_id, &submission.input_id)
                    .await?;
            }
            return Ok(outcome);
        }

        // A lost approval or cancellation belongs to the dead host. Neither
        // is authority to start a replacement or schedule its durable queue.
        if submission.kind != InputKind::User {
            // #732: a cancel must reconcile an ownerless open turn instead of
            // acknowledging a no-op. With a live turn the slot check below
            // still binds the cancel to that turn.
            self.reconcile_ownerless_turns(logical_id).await?;
        }
        let runtime = if submission.kind == InputKind::User {
            self.ensure_live(logical_id).await?;
            let runtime = self.runtime(logical_id)?;
            runtime.ready_for_input().await?;
            if runtime.vault.is_none() && self.config.sandbox.is_some() {
                self.reattach_workspace(&row).await?;
            }
            Some(runtime)
        } else {
            self.slot_for(logical_id)
        };
        let cancel = submission.is_cancel();
        if cancel
            && runtime.is_none()
            && crate::service::persisted_turn_resume_required(store, &row).await?
        {
            return Err(SwarmError::upstream_unavailable("session_resume_required"));
        }
        let mut admission = match &runtime {
            Some(runtime) => Some(Arc::clone(runtime.gate.admission()).lock_owned().await),
            None => None,
        };
        if let Some(admitted) = &runtime {
            self.require_current_runtime(logical_id, admitted)?;
        }
        // 在 admission 内只读一次 slot；旧 turn 可以不取 admission 就清理 slot。
        let admitted_slot = runtime.as_ref().and_then(|runtime| runtime.gate.slot());
        if submission.kind == InputKind::User {
            let runtime = runtime.as_ref().expect("user input attached a host");
            let steer_admitted = (submission.mode == InputMode::Steer)
                .then(|| {
                    admitted_slot
                        .as_ref()
                        .map(|slot| slot.request_id.clone())
                        .or_else(|| {
                            (runtime.log.is_waiting_turn()
                                || runtime.log.active_request().is_some())
                            .then(|| runtime.log.accepted_turn_id())
                            .flatten()
                        })
                })
                .flatten();
            if let Some(admitted_turn) = steer_admitted {
                drop(admission);
                #[cfg(test)]
                runtime.steer_waiting.notify_one();
                // 在调用方排队，不能让 spawn 调度重排取锁顺序。
                let guard = Arc::clone(runtime.gate.steer()).lock_owned().await;
                let activity = self.activity.acquire(ActivityKind::Commit);
                let handle = {
                    let store = Arc::clone(&self.store);
                    let runtime = Arc::clone(runtime);
                    let submission = submission.clone();
                    let logical_id = logical_id.clone();
                    let fingerprint = fingerprint.clone();
                    let inflight = Arc::clone(&self.inflight_commits);
                    // 登记到受管任务并持有活动凭证：调用方的 HTTP future 被
                    // 丢弃时，已开始的 steer 仍完成派发或回滚。
                    self.tasks.spawn(async move {
                        let _steer = guard;
                        let _activity = activity;
                        Self::handoff_steer(
                            store.as_ref(),
                            &runtime,
                            &submission,
                            &logical_id,
                            &fingerprint,
                            &admitted_turn,
                            &inflight,
                        )
                        .await
                    })
                };
                if let Some(outcome) = handle.await.map_err(|_| {
                    SwarmError::new(
                        ErrorKind::Unavailable,
                        ErrorCode::AgentError,
                        "steer handoff task terminated",
                    )
                    .with_details(json!({ "operation": "steer_handoff" }))
                })?? {
                    return Ok(outcome);
                }
                // NoTurn：任务已经释放 steer，回退必须重新获得普通 turn 的准入权。
                admission = Some(Arc::clone(runtime.gate.admission()).lock_owned().await);
                self.require_current_runtime(logical_id, runtime)?;
                if runtime.is_running() || runtime.log.has_open_turn() {
                    return Self::existing_input(
                        store,
                        logical_id,
                        &submission,
                        &fingerprint,
                        &self.inflight_commits,
                    )
                    .await?
                    .ok_or_else(SwarmError::turn_in_progress);
                }
            } else if admitted_slot.is_some() || runtime.log.has_open_turn() {
                return Self::existing_input(
                    store,
                    logical_id,
                    &submission,
                    &fingerprint,
                    &self.inflight_commits,
                )
                .await?
                .ok_or_else(SwarmError::turn_in_progress);
            }
        }

        let cancel_target = admitted_slot
            .as_ref()
            .filter(|_| cancel)
            .map(|slot| slot.request_id.clone());
        // A queued cancellation is decided under the same admission guard that
        // observed the slot. Dropping it and cancelling "whatever is current"
        // could let a later turn become the target.
        if cancel {
            if let Some(runtime) = &runtime {
                if let Some(outcome) = Self::existing_input(
                    store,
                    logical_id,
                    &submission,
                    &fingerprint,
                    &self.inflight_commits,
                )
                .await?
                {
                    drop(admission.take());
                    self.redeliver_cancel(logical_id, &submission.input_id)
                        .await?;
                    return Ok(outcome);
                }
                // Admission ties the public turn ID to this slot (or queued
                // reservation). Never retarget a stale UI action to its successor.
                let turn_id = runtime.log.accepted_turn_id();
                submission.kind.check_cancel_target(turn_id.as_deref())?;
                if let Some(target) = cancel_target.as_deref() {
                    drop(admission.take());
                    self.cancel_turn(logical_id, Some(target))
                        .await
                        .map_err(cancel_delivery_failure)?;
                } else if let Some(turn_id) = turn_id {
                    let active = runtime.log.active_request();
                    if runtime.log.is_waiting_turn() {
                        runtime
                            .log
                            .cancel_waiting_turn(&turn_id)
                            .await
                            .map_err(cancel_delivery_failure)?;
                        drop(admission.take());
                        if let Err(error) = runtime.child.cancel(None).await {
                            tracing::warn!(
                                logical_id = logical_id.as_str(),
                                %error,
                                "swarm waiting cancel could not notify the host"
                            );
                        }
                    } else if let Some(active) = active {
                        drop(admission.take());
                        self.cancel_turn(logical_id, Some(&active))
                            .await
                            .map_err(cancel_delivery_failure)?;
                        // Attempt 在取消与检查之间进入等待：同一 Turn 仍需关闭。
                        let waiting_same_turn = {
                            let _admission = runtime.gate.admission().lock().await;
                            runtime.log.is_waiting_turn()
                                && runtime.log.accepted_turn_id().as_deref()
                                    == Some(turn_id.as_str())
                        };
                        if waiting_same_turn {
                            let _admission = runtime.gate.admission().lock().await;
                            runtime
                                .log
                                .cancel_waiting_turn(&turn_id)
                                .await
                                .map_err(cancel_delivery_failure)?;
                            drop(_admission);
                            if let Err(error) = runtime.child.cancel(None).await {
                                tracing::warn!(
                                    logical_id = logical_id.as_str(),
                                    %error,
                                    "swarm waiting cancel could not notify the host"
                                );
                            }
                        }
                    } else {
                        runtime
                            .log
                            .cancel_unstarted_turn(&turn_id)
                            .await
                            .map_err(cancel_delivery_failure)?;
                    }
                }
            } else {
                submission.kind.check_cancel_target(None)?;
            }
        }
        if submission.kind != InputKind::User {
            drop(admission.take());
        }

        let vault = runtime
            .as_ref()
            .filter(|_| submission.kind == InputKind::User)
            .and_then(|runtime| runtime.vault.clone());
        // A first submission may have completed while this one waited for admission.
        if vault.is_some() {
            if let Some(outcome) = Self::existing_input(
                store,
                logical_id,
                &submission,
                &fingerprint,
                &self.inflight_commits,
            )
            .await?
            {
                return Ok(outcome);
            }
        }
        // The receipt write is the commit point; the managed task owns every
        // later step, so dropping this HTTP future cannot strand an accepted
        // input between the receipt and its turn reservation.
        self.run_commit(PreparedInput {
            logical_id: logical_id.clone(),
            submission,
            fingerprint,
            runtime,
            admission,
            vault,
            cancel_target,
            expose_input_id: true,
            wait_terminal,
        })
        .await
    }
}
