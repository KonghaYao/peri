//! Session actor 对 SwarmService 的实现。

use super::*;
use crate::domain::{
    EnvironmentFilePage, EnvironmentFileRequest, EnvironmentFilesWindow, OfficialEnvironmentFile,
};

#[async_trait]
impl SwarmService for AcpSwarmService {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        let cwd = command.cwd.to_string_lossy().into_owned();
        let _create = self.create_lock.lock().await;

        let vaults = self.vaults();
        let legacy = crate::service::session_agent::SessionAgentFields {
            model: command.model.clone(),
            instructions: command.instructions.clone(),
            mcp_tools: command.mcp_tools.clone(),
        };
        // Read the row before any registry lookup: an existing session is
        // addressed by its frozen snapshot, never by the current definition.
        let mut existing = self
            .store
            .swarm_get_session(command.logical_id.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?;
        // The create resolution is only consumed when no row appears. A row
        // reconciled from an interrupted commit is an attach.
        let mut pending_create = None;
        if existing.is_none() {
            match crate::service::session_agent::resolve_create(
                self.store.as_ref(),
                command.saved_agent.as_ref(),
                legacy.clone(),
            )
            .await
            {
                Ok(resolved) => {
                    let model = self.resolve_model(resolved.model.as_deref())?;
                    let effective = with_effective_agent(
                        &command,
                        resolved.model.clone(),
                        resolved.instructions.clone(),
                        resolved.mcp_tools.clone(),
                    );
                    // The dedicated-mount decision consumes the effective tools,
                    // so it must see the saved definition rather than an empty
                    // request list.
                    let dedicated = vaults.create_intent(&effective)?;
                    if dedicated {
                        self.check_vault_admission()?;
                    }
                    let (reconciled, retry_root) = vaults
                        .reconcile_create(command.logical_id.as_str(), dedicated)
                        .await?;
                    existing = reconciled;
                    pending_create = Some((resolved, model, dedicated, retry_root));
                }
                Err(error) => {
                    // A COMMIT whose result was lost may have persisted the row
                    // while this attempt resolved. Re-read before reporting the
                    // lookup failure; a row that is now visible is the attach
                    // authority, not the candidate definition.
                    existing = self
                        .store
                        .swarm_get_session(command.logical_id.as_str())
                        .await
                        .map_err(|read_error| store_failure("get_session", read_error))?;
                    if existing.is_none() {
                        return Err(error);
                    }
                }
            }
        }
        if let Some(row) = existing {
            self.require_vault_owner(&row).await?;
            let effective = crate::service::session_agent::resolve_attach(
                &row,
                command.saved_agent.as_ref(),
                legacy,
            )?;
            let model = self.resolve_model(effective.model.as_deref())?;
            crate::service::session_agent::compare_attach(&row, &effective, model.clone())?;
            let command = with_effective_agent(
                &command,
                effective.model.clone(),
                effective.instructions.clone(),
                effective.mcp_tools.clone(),
            );
            let dedicated = vaults.create_intent(&command)?;
            if dedicated {
                self.check_vault_admission()?;
            }
            vaults.check_create_identity(&row, &command).await?;
            if row.cwd != cwd {
                return Err(SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId already exists with a different cwd",
                )
                .with_details(json!({ "field": "cwd" })));
            }
            if command.metadata_conflicts_with(&row.metadata) {
                return Err(SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId already exists with different metadata",
                )
                .with_details(json!({ "field": "metadata" })));
            }
            if command.prompt_cache_options_conflict_with(&row.prompt_cache_options) {
                return Err(SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId already exists with different prompt cache options",
                )
                .with_details(json!({ "field": "prompt_cache_options" })));
            }
            check_environment_identity(&row.environment, &command)?;
            if matches!(
                row.state,
                SessionState::Creating | SessionState::VaultCreating
            ) {
                // The previous attempt persisted the identity before starting
                // the Peri session and never reached `Idle`; reconcile against
                // that row instead of creating a second identity.
                return self.recover_creating_row(&command, &row, model).await;
            }
            // A cold retry with an unkeyed initial input cannot distinguish the
            // interrupted command from new intent. Return the stored session;
            // a keyed user submission is the unambiguous re-entry operation.
            if !self.is_live(&command.logical_id)
                && (command.initial_input.is_none()
                    || self.last_seq(&command.logical_id).await? > 0
                    || crate::service::persisted_turn_resume_required(self.store.as_ref(), &row)
                        .await?)
            {
                return Ok(CreateSessionResult {
                    session: self.view_by_id(&command.logical_id).await?,
                    created: false,
                    pending_initial: None,
                });
            }
            // A host restart leaves the row but no in-process child; attach it
            // with the persisted identity before running an initial input
            // (`design §6.4-2`, S9a4b). `ensure_live` never prompts or replays.
            if !self.ensure_live(&command.logical_id).await? {
                tracing::warn!(
                    logical_id = command.logical_id.as_str(),
                    "session row disappeared during reattach"
                );
                return Err(SwarmError::upstream_unavailable("session_not_live"));
            }
            let runtime = self
                .runtime(&command.logical_id)
                .map_err(|_| SwarmError::upstream_unavailable("session_not_live"))?;
            let mut pending_initial = None;
            if let Some(text) = command.initial_input.as_deref() {
                pending_initial = self
                    .accept_initial_input(
                        &runtime,
                        &command.logical_id,
                        text,
                        command.initial_input_id.as_deref(),
                        command.defer_initial_turn,
                    )
                    .await?;
            }
            let session = self.view_by_id(&command.logical_id).await?;
            return Ok(CreateSessionResult {
                session,
                created: false,
                pending_initial,
            });
        }

        let (resolved, model, dedicated, retry_root) =
            pending_create.expect("the create resolution is kept while no session row exists");
        let command = with_effective_agent(
            &command,
            resolved.model.clone(),
            resolved.instructions.clone(),
            resolved.mcp_tools.clone(),
        );
        // Resolve the identity before any reservation: a caller-supplied id the
        // host can never honor must not leave a workspace binding behind.
        let root_session_id = match (retry_root, command.root_session_id.as_deref()) {
            (Some(root), requested) => {
                validate_root_session_id(&root)?;
                if requested.is_some_and(|requested| requested != root) {
                    return Err(SwarmError::new(
                        ErrorKind::Conflict,
                        ErrorCode::IdentityConflict,
                        "requested root differs from the closed Vault reservation",
                    ));
                }
                root
            }
            (None, Some(reserved)) => {
                validate_root_session_id(reserved)?;
                reserved.to_owned()
            }
            (None, None) => new_root_session_id(),
        };
        // S8a3a: bind and start the workspace before the host is assembled, so
        // `session/new` already carries the workspace entry.
        let attach_vault = if dedicated {
            let guard = self.attach_lock.lock().await;
            self.check_vault_admission()?;
            Some(guard)
        } else {
            None
        };
        let (environment, reservation) = if dedicated {
            (EnvironmentRef::none(), None)
        } else {
            self.bind_environment(&command).await?
        };
        let now = peri_time::now_utc_rfc3339();
        let mut row = SwarmSessionRow {
            logical_id: command.logical_id.as_str().to_owned(),
            root_session_id: root_session_id.clone(),
            actor_key: ActorKey::new(command.logical_id.clone()).storage_key(),
            cwd: cwd.clone(),
            state: SessionState::Creating,
            model: model.clone(),
            instructions: resolved.instructions,
            mcp_tools: resolved.mcp_tools,
            agent_id: resolved.agent_id,
            agent: resolved.attributes,
            environment,
            metadata: command.metadata_for_new_row(),
            prompt_cache_options: command.prompt_cache_options_for_new_row(),
            created_at: now.clone(),
            last_activity_at: now,
            last_item_seq: 0,
        };
        // Persist the reserved identity **before** `session/new` (`design §3`).
        // A crash between the two writes then leaves a row that names the root
        // id, and the retry reconciles against it instead of minting a second
        // one. The row is also the precondition for starting a host: without an
        // addressable mapping there is no session to create.
        if dedicated {
            row = vaults.create(row, &command).await?;
        }
        let (workspace, persisted) = match reservation {
            _ if dedicated => (None, Ok(())),
            Some((workspace, binding)) => (
                Some(workspace),
                self.store
                    .swarm_create_hosted_session(
                        row.clone(),
                        binding,
                        command.environment_id.is_some(),
                    )
                    .await,
            ),
            None => (None, self.store.swarm_upsert_session(row.clone()).await),
        };
        if let Err(error) = persisted {
            if command.environment_id.is_none() {
                if let (Some(client), Some(workspace)) = (&self.config.sandbox, &workspace) {
                    // Cleanup policy for a reservation whose persistence failed:
                    //
                    // - `Conflict` is a deterministic rollback (another create won
                    //   the same logical id): this transaction did not commit and
                    //   the winner only references its own environment.
                    // - Every other error leaves the COMMIT result unknown. The
                    //   recheck runs on another connection and does not wait for
                    //   an in-flight COMMIT, so `Ok(None)` cannot prove a rollback
                    //   either; a row landing later would point at a stopped
                    //   sandbox. Release the reservation only when the visible row
                    //   belongs to another environment; keep it when the row
                    //   references this reservation or the outcome is unknown.
                    if matches!(error, crate::store::StoreError::Conflict(_)) {
                        client
                            .close_best_effort(&workspace.logical_env_id, "create_session_cleanup")
                            .await;
                    } else {
                        match self
                            .store
                            .swarm_get_session(command.logical_id.as_str())
                            .await
                        {
                            Ok(Some(row))
                                if row.environment.id.as_deref()
                                    == Some(workspace.logical_env_id.as_str()) =>
                            {
                                tracing::warn!(
                                    logical_id = command.logical_id.as_str(),
                                    "hosted session create reported failure but its own row is persisted; keeping the sandbox for the retry"
                                );
                            }
                            Ok(Some(_)) => {
                                tracing::warn!(
                                    logical_id = command.logical_id.as_str(),
                                    "hosted session create lost the identity race to another environment; releasing this reservation"
                                );
                                client
                                    .close_best_effort(
                                        &workspace.logical_env_id,
                                        "create_session_cleanup",
                                    )
                                    .await;
                            }
                            Ok(None) => tracing::warn!(
                                logical_id = command.logical_id.as_str(),
                                "hosted session create failed and its COMMIT result is unknown; sandbox kept"
                            ),
                            Err(recheck) => tracing::warn!(
                                logical_id = command.logical_id.as_str(),
                                error = %recheck,
                                "could not verify whether the hosted session create persisted; sandbox not stopped"
                            ),
                        }
                    }
                }
            }
            return Err(match error {
                crate::store::StoreError::Conflict(_) => SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId was created concurrently with a different identity",
                )
                .with_details(json!({ "field": "logicalId" })),
                crate::store::StoreError::NotFound(_) if command.environment_id.is_some() => {
                    SwarmError::upstream_unavailable("sandbox_binding_changed")
                }
                error => store_failure("upsert_session", error),
            });
        }
        let spawned = if dedicated {
            self.spawn_vault_runtime(&row, model, VaultHostEntry::New, false)
                .await
                .map(|(runtime, opening)| (runtime, Some(opening)))
        } else {
            self.spawn_runtime(SpawnRequest {
                logical_id: &command.logical_id,
                cwd: &command.cwd,
                model,
                instructions: command.instructions.clone(),
                mcp_tools: &command.mcp_tools,
                workspace: workspace.as_ref(),
                root_session_id: root_session_id.clone(),
            })
            .await
            .map(|runtime| (runtime, None))
        };
        let (runtime, opening) = match spawned {
            Ok(result) => result,
            Err(error) => {
                // Keep the `Creating` row: it is the durable record of the
                // reserved id, so the retry addresses the same session and
                // never re-derives an identity from a fresh UUID.
                tracing::warn!(
                    logical_id = command.logical_id.as_str(),
                    root_session_id = %root_session_id,
                    "swarm session create failed after the identity was persisted; the row stays creating"
                );
                return Err(error);
            }
        };
        if let Some(opening) = opening {
            self.publish_vault_runtime(&row, Arc::clone(&runtime), opening)
                .await?;
        } else if let Err(error) = self
            .store
            .swarm_update_session(SwarmSessionUpdate {
                logical_id: row.logical_id.clone(),
                state: SessionState::Idle,
                last_item_seq: row.last_item_seq,
                last_activity_at: peri_time::now_utc_rfc3339(),
            })
            .await
        {
            let shutdown = runtime.child.shutdown().await;
            tracing::warn!(
                logical_id = command.logical_id.as_str(),
                report = shutdown.report,
                "swarm session row promotion failed; host shut down"
            );
            return Err(store_failure("update_session", error));
        } else {
            self.sessions
                .lock()
                .insert(row.logical_id, Arc::clone(&runtime));
        }
        drop(attach_vault);

        let mut pending_initial = None;
        if let Some(text) = command.initial_input.as_deref() {
            pending_initial = self
                .accept_initial_input(
                    &runtime,
                    &command.logical_id,
                    text,
                    command.initial_input_id.as_deref(),
                    command.defer_initial_turn,
                )
                .await?;
        }
        let session = self.view_by_id(&command.logical_id).await?;
        Ok(CreateSessionResult {
            session,
            created: true,
            pending_initial,
        })
    }

    async fn get_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        self.view_by_id(logical_id).await
    }

    async fn retrieve_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        let session = self.get_session(logical_id).await?;
        Ok(
            crate::service::environments::with_live_sandbox(self.config.sandbox.as_ref(), session)
                .await,
        )
    }

    async fn list_sessions(&self, window: SessionsWindow) -> Result<SessionPage, SwarmError> {
        let mut page =
            crate::service::list_sessions_from_store(self.store.as_ref(), &window).await?;
        // The list reads rows, but a pending approval lives in the live actor.
        // Overlay it so the list is not stale for the one state the caller must
        // act on.
        for view in &mut page.data {
            let logical_id = LogicalId::parse(&view.logical_id)?;
            let runtime = self.sessions.lock().get(logical_id.as_str()).cloned();
            if let Some(runtime) = runtime {
                if runtime.child.recovering() {
                    view.state = SessionState::Running;
                    view.status = crate::domain::SessionStatus::InProgress;
                }
                runtime.log.settle_expired_approvals().await?;
            }
            let required_actions = self.live_required_actions(&logical_id);
            if required_actions.is_empty() {
                continue;
            }
            view.status = crate::domain::SessionStatus::RequiresAction;
            view.required_actions = required_actions;
        }
        Ok(page)
    }

    async fn agent_metrics(&self, window: MetricsWindow) -> Result<AgentMetrics, SwarmError> {
        // Cross-session by construction: the report is read from the store,
        // which every live actor writes its turns into.
        crate::service::usage::agent_metrics(self.store.as_ref(), &window).await
    }

    async fn update_session(
        &self,
        logical_id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        let _attach = self.attach_lock.lock().await;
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
        let runtime = self.sessions.lock().get(logical_id.as_str()).cloned();
        let _admission = match runtime.as_ref() {
            Some(runtime) => Some(runtime.admission.lock().await),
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
            // configuration the next turn does not use.
            if let Some(shutdown) = self.shutdown(logical_id).await {
                tracing::info!(
                    logical_id = logical_id.as_str(),
                    report = shutdown.report,
                    "swarm host restarted after a session update"
                );
            }
            self.channels.lock().remove(logical_id.as_str());
        }
        // The final projection runs the read-side reconciliation, which needs
        // this session's admission itself. All mutation checks are done, so the
        // lock was only held to keep an accept from opening a turn during them.
        drop(_admission);
        self.view_by_id(logical_id).await
    }

    async fn delete_session(&self, logical_id: &LogicalId) -> Result<(), SwarmError> {
        let _attach = self.attach_lock.lock().await;
        // Same stale-turn reconciliation as `update_session` (#732).
        self.reconcile_ownerless_turns(logical_id).await?;
        let row = self.require_row(logical_id).await?;
        let runtime = self.sessions.lock().get(logical_id.as_str()).cloned();
        let _admission = match runtime.as_ref() {
            Some(runtime) => Some(runtime.admission.lock().await),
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
        if let Some(shutdown) = self.shutdown(logical_id).await {
            tracing::info!(
                logical_id = logical_id.as_str(),
                report = shutdown.report,
                "swarm host stopped by session delete"
            );
        }
        self.channels.lock().remove(logical_id.as_str());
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
        self.reconcile_ownerless_turns(logical_id).await?;
        self.require_row(logical_id).await?;
        crate::service::get_turn_from_store(self.store.as_ref(), logical_id.as_str(), turn_id).await
    }

    async fn list_subagents(
        &self,
        logical_id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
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

    async fn get_subagent(
        &self,
        logical_id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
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
    ) -> Result<AcceptedInput, SwarmError> {
        let row = self.require_row(logical_id).await?;
        if submission.is_empty() {
            return Err(SwarmError::empty_input());
        }
        let fingerprint = submission.fingerprint();
        let store = self.store.as_ref();

        // 幂等重放必须早于 `ensure_live`：接管中断会话会失败丢失的 turn，
        // 让一次重复受理产生持久化副作用（`actor_runtime_test` 的
        // `interrupted::*` 三条断言正是这个契约）。
        if let Some(outcome) =
            Self::existing_input(store, logical_id, &submission, &fingerprint).await?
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
        if submission.kind == InputKind::Control {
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
            self.sessions.lock().get(logical_id.as_str()).cloned()
        };
        let cancel = submission.is_cancel();
        if cancel
            && runtime.is_none()
            && crate::service::persisted_turn_resume_required(store, &row).await?
        {
            return Err(SwarmError::upstream_unavailable("session_resume_required"));
        }
        let mut admission = match &runtime {
            Some(runtime) => Some(runtime.admission.lock().await),
            None => None,
        };
        if let Some(admitted) = &runtime {
            self.require_current_runtime(logical_id, admitted)?;
        }
        // 在 admission 内只读一次 slot；旧 turn 可以不取 admission 就清理 slot。
        let admitted_slot = runtime
            .as_ref()
            .and_then(|runtime| runtime.turn.borrow().clone());
        if submission.kind == InputKind::User {
            let runtime = runtime.as_ref().expect("user input attached a host");
            if let Some(slot) = admitted_slot
                .as_ref()
                .filter(|_| submission.mode == InputMode::Steer)
            {
                drop(admission);
                #[cfg(test)]
                runtime.steer_waiting.notify_one();
                // 在调用方排队，不能让 spawn 调度重排取锁顺序。
                let guard = Arc::clone(&runtime.steer).lock_owned().await;
                let handle = {
                    let store = Arc::clone(&self.store);
                    let runtime = Arc::clone(runtime);
                    let submission = submission.clone();
                    let logical_id = logical_id.clone();
                    let fingerprint = fingerprint.clone();
                    let admitted_turn = slot.request_id.clone();
                    tokio::spawn(async move {
                        // 丢弃 JoinHandle 不会取消任务；guard 随任务保留至派发或回滚结束。
                        let _steer = guard;
                        Self::handoff_steer(
                            store.as_ref(),
                            &runtime,
                            &submission,
                            &logical_id,
                            &fingerprint,
                            &admitted_turn,
                        )
                        .await
                    })
                };
                if let Some(accepted) = handle.await.map_err(|_| {
                    SwarmError::new(
                        ErrorKind::Unavailable,
                        ErrorCode::AgentError,
                        "steer handoff task terminated",
                    )
                    .with_details(json!({ "operation": "steer_handoff" }))
                })?? {
                    return Ok(accepted);
                }
                // NoTurn：任务已经释放 steer，回退必须重新获得普通 turn 的准入权。
                admission = Some(runtime.admission.lock().await);
                self.require_current_runtime(logical_id, runtime)?;
                if runtime.is_running() || runtime.log.has_open_turn() {
                    return Self::existing_input(store, logical_id, &submission, &fingerprint)
                        .await?
                        .ok_or_else(SwarmError::turn_in_progress);
                }
            } else if admitted_slot.is_some() || runtime.log.has_open_turn() {
                return Self::existing_input(store, logical_id, &submission, &fingerprint)
                    .await?
                    .ok_or_else(SwarmError::turn_in_progress);
            }
        }

        let cancel_target = admitted_slot
            .as_ref()
            .filter(|_| cancel)
            .map(|slot| slot.request_id.clone());
        // 取消下发会重新取准入锁；普通用户输入则要持锁到 user item 占住待运行的 turn。
        if submission.kind != InputKind::User {
            drop(admission.take());
        }

        // 取消先下发、后写收据：未送达的取消不能留下“已受理”的持久事实，
        // 否则同键重试会命中收据，再也不会发第二次 `session/cancel`。
        if let Some(target) = cancel_target.as_deref() {
            self.cancel_turn(logical_id, Some(target))
                .await
                .map_err(cancel_delivery_failure)?;
        }

        let vault = runtime
            .as_ref()
            .filter(|_| submission.kind == InputKind::User)
            .and_then(|runtime| runtime.vault.as_ref());
        // A first submission may have completed while this one waited for admission.
        if vault.is_some() {
            if let Some(accepted) =
                Self::existing_input(store, logical_id, &submission, &fingerprint).await?
            {
                return Ok(accepted);
            }
        }
        let (disposition, vault_hold) =
            Self::put_input(store, logical_id, &submission, &fingerprint, vault).await?;
        if let Some(target) = cancel_target.as_deref() {
            self.note_cancel_target(logical_id, &submission.input_id, target);
        }
        if disposition == Disposition::Existing {
            drop(admission);
            let outcome = Self::input_outcome(store, logical_id, &submission, disposition).await?;
            return Ok(AcceptedInput::settled(outcome));
        }
        let pending_turn = if let Some(runtime) = runtime
            .as_ref()
            .filter(|_| submission.kind == InputKind::User)
        {
            let text = submission.effective_text();
            let (_, item_id) = runtime
                .log
                .record_user_input(Some(&submission.input_id), &text)
                .await?;
            let turn_id = turn_id_for_item(&item_id);
            debug_assert_eq!(
                turn_id,
                crate::domain::turn_id_for_input(&submission.input_id),
                "the reservation and the user item must name the same turn"
            );
            // #731: the 202's promise must be a durable fact. The queued row is
            // written before the response; `begin_turn` reuses this same row.
            self.reserve_turn(runtime, &submission.input_id, &turn_id)
                .await?;
            Some(PendingTurn {
                logical_id: logical_id.clone(),
                text,
                turn_id,
                input_id: Some(submission.input_id.clone()),
                vault_hold,
            })
        } else {
            None
        };
        drop(admission);
        let outcome = Self::input_outcome(store, logical_id, &submission, disposition).await?;
        // 普通 turn 仍由调用方在 202 后运行，不能在受理时等待模型。
        Ok(AcceptedInput {
            outcome,
            pending_turn,
        })
    }

    async fn run_pending_turn(&self, pending: PendingTurn) -> Result<(), SwarmError> {
        let runtime = self.runtime(&pending.logical_id)?;
        self.run_turn(
            &runtime,
            &pending.text,
            &pending.turn_id,
            pending.input_id.as_deref(),
            pending.vault_hold,
        )
        .await
    }

    async fn list_items(
        &self,
        logical_id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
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
        let (hub, live) = {
            // Register while deletion is excluded. Unknown sessions should
            // fail before a hub is allocated, even for a tail subscription.
            let _attach = self.attach_lock.lock().await;
            self.require_row(logical_id).await?;
            let hub = self.hub_for(logical_id.as_str());
            // A later host attachment uses the same hub. Subscribe before
            // reading the replay window so concurrent appends can reach us.
            let live = hub.sender.subscribe();
            (hub, live)
        };
        let backlog = self.subscribe_backlog(logical_id, start).await?;
        hub.tail
            .fetch_max(self.last_seq(logical_id).await?, Ordering::Relaxed);
        Ok(EventSubscription::new(backlog, live, hub.tail))
    }

    async fn respond_required_action(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        decision: ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        AcpSwarmService::respond_required_action(self, logical_id, request_id, decision, input_id)
            .await
    }

    async fn open_stream(&self, logical_id: &LogicalId) -> EventSubscription {
        let hub = self.hub_for(logical_id.as_str());
        // Best effort: a new session has no items; an existing one may have
        // history from before this stream was opened (`stream:true` create).
        if let Ok(last_seq) = self.store.swarm_last_seq(logical_id.as_str()).await {
            hub.tail.fetch_max(last_seq, Ordering::Relaxed);
        }
        let live = hub.sender.subscribe();
        EventSubscription::new(Vec::new(), live, hub.tail)
    }

    async fn create_environment(&self) -> Result<OfficialEnvironment, SwarmError> {
        crate::service::environments::create(self.store.as_ref(), self.config.sandbox.as_ref())
            .await
    }

    async fn get_environment(
        &self,
        environment_id: &str,
    ) -> Result<OfficialEnvironment, SwarmError> {
        crate::service::environments::get(
            self.store.as_ref(),
            self.config.sandbox.as_ref(),
            environment_id,
        )
        .await
    }

    async fn delete_environment(&self, environment_id: &str) -> Result<(), SwarmError> {
        crate::service::environments::delete(
            self.store.as_ref(),
            self.config.sandbox.as_ref(),
            environment_id,
        )
        .await
    }

    async fn list_environments(
        &self,
        window: EnvironmentsWindow,
    ) -> Result<EnvironmentPage, SwarmError> {
        crate::service::environments::list(
            self.store.as_ref(),
            self.config.sandbox.as_ref(),
            &window,
        )
        .await
    }

    async fn create_environment_file(
        &self,
        environment_id: &str,
        request: EnvironmentFileRequest,
    ) -> Result<OfficialEnvironmentFile, SwarmError> {
        crate::service::environments::create_file(
            self.store.as_ref(),
            self.config.sandbox.as_ref(),
            environment_id,
            request,
        )
        .await
    }

    async fn list_environment_files(
        &self,
        environment_id: &str,
        window: EnvironmentFilesWindow,
    ) -> Result<EnvironmentFilePage, SwarmError> {
        crate::service::environments::list_files(
            self.store.as_ref(),
            self.config.sandbox.as_ref(),
            environment_id,
            &window,
        )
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

/// Clone a create command with the resolved saved-agent fields.
fn with_effective_agent(
    command: &CreateSessionCommand,
    model: Option<String>,
    instructions: Option<String>,
    mcp_tools: Vec<crate::domain::McpToolSpec>,
) -> CreateSessionCommand {
    let mut effective = command.clone();
    effective.model = model;
    effective.instructions = instructions;
    effective.mcp_tools = mcp_tools;
    effective.saved_agent = None;
    effective
}
