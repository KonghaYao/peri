//! 会话创建路径：身份决策、环境预留与首个 turn 的受理。
//!
//! [`SessionCommands::create_session`] 的实现体放在这里，`api.rs` 只保留端口转发，
//! 让单键执行者的命令面与创建路径各自可读。

use super::*;
use uuid::Uuid;

impl AcpSwarmService {
    /// The body of [`SessionCommands::create_session`].
    ///
    /// Kept in its own module: the create path resolves the identity, persists
    /// it before `session/new` and reconciles an interrupted attempt, while
    /// `api.rs` answers only for the port itself.
    ///
    /// The command has two phases. Identity resolution, row writes, host
    /// assembly and publication run under the single-key `structure` lock;
    /// the first turn is accepted **outside** it. Holding the lock across a
    /// model turn made a same-key cancel (and every other key's host) wait for
    /// the opener, and it forced the attach path to re-enter the lock.
    pub(crate) async fn create_session_command(
        &self,
        command: CreateSessionCommand,
        reserved: Option<Box<dyn InitPermit>>,
    ) -> Result<CreateSessionResult, SwarmError> {
        self.ensure_key(command.logical_id.as_str())?;
        let (created, initial_runtime) = {
            // Cold-key admission covers the store reads, the identity writes and
            // the host assembly. It is released before the initial turn: the
            // pool must not be held across a reasoning turn.
            let _admission = match reserved {
                Some(permit) => Some(permit),
                None => self.admit_cold_key(&command.logical_id).await?,
            };
            self.activate().await?;
            // An Automation can retry create before any ordinary input wakes
            // an orphaned queue. Settle it before reading the opener receipt.
            // The settlement acquires structure and proves absence of an owner.
            if command.initial_input_id.is_some() {
                self.settle_unstarted_turns(&command.logical_id).await?;
            }
            let _structure = self.structure.lock().await;
            self.create_structure(&command).await?
        };
        if let (Some(runtime), Some(text)) = (initial_runtime, command.initial_input.as_deref()) {
            self.accept_initial_input(
                &runtime,
                &command.logical_id,
                text,
                command.initial_input_id.as_deref(),
                command.defer_initial_turn,
            )
            .await?;
        }
        let session = self.view_by_id(&command.logical_id).await?;
        Ok(CreateSessionResult { session, created })
    }

    /// The structure phase; returns `(created, runtime for the initial input)`.
    async fn create_structure(
        &self,
        command: &CreateSessionCommand,
    ) -> Result<(bool, Option<Arc<SessionRuntime>>), SwarmError> {
        if self.is_retired() {
            // The entry was closed while this create waited for `structure`;
            // the successor owns the key now.
            return Err(Self::generation_closed());
        }
        self.confirm_pending_stop(&command.logical_id).await?;
        let cwd = command.cwd.to_string_lossy().into_owned();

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
                        command,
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
                command,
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
                // that row instead of creating a second identity. The first
                // turn is accepted by the caller after the structure lock.
                let plan = self.recover_creating_row(&command, &row).await?;
                return Ok((false, plan));
            }
            // An Automation opener has its own stable input key. A lost
            // acknowledgement is resolved from that receipt even after sleep.
            // Existing history alone cannot prove this invocation ran.
            let keyed_opener = command
                .initial_input_id
                .as_deref()
                .zip(command.initial_input.as_deref());
            if let Some((key, text)) = keyed_opener {
                let submission = crate::vaults::session::initial_submission(key, text);
                if Self::existing_input(
                    self.store.as_ref(),
                    &command.logical_id,
                    &submission,
                    &submission.fingerprint(),
                    &self.inflight_commits,
                )
                .await?
                .is_some()
                {
                    return Ok((false, None));
                }
            }
            // A cold retry with an unkeyed initial input cannot distinguish the
            // interrupted command from new intent. Return the stored session;
            // a keyed user submission is the unambiguous re-entry operation.
            if keyed_opener.is_none()
                && !self.is_live(&command.logical_id)
                && (command.initial_input.is_none()
                    || self.last_seq(&command.logical_id).await? > 0
                    || crate::service::persisted_turn_resume_required(self.store.as_ref(), &row)
                        .await?)
            {
                return Ok((false, None));
            }
            // A host restart leaves the row but no in-process child; attach it
            // with the persisted identity before running an initial input
            // (`design §6.4-2`, S9a4b). `ensure_live_locked` never prompts or
            // replays; it is the locked form because this path holds
            // `structure` already.
            if !self.ensure_live_locked(&command.logical_id).await? {
                tracing::warn!(
                    logical_id = command.logical_id.as_str(),
                    "session row disappeared during reattach"
                );
                return Err(SwarmError::upstream_unavailable("session_not_live"));
            }
            let runtime = self
                .runtime(&command.logical_id)
                .map_err(|_| SwarmError::upstream_unavailable("session_not_live"))?;
            return Ok((false, Some(runtime)));
        }

        let (resolved, model, dedicated, retry_root) =
            pending_create.expect("the create resolution is kept while no session row exists");
        let command = with_effective_agent(
            command,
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
        if dedicated {
            self.check_vault_admission()?;
        }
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
                entry: crate::actor::runtime::SessionEntry::New,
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
            self.discard_unpublished(&command.logical_id, runtime).await;
            return Err(store_failure("update_session", error));
        } else {
            self.publish_runtime(Arc::clone(&runtime));
        }
        Ok((true, Some(runtime)))
    }
}

/// A caller-reserved root id must be the shape Peri accepts (UUIDv7).
///
/// Validating before the row is written keeps a refused identity out of the
/// store: a `creating` row the host can never honor would make every retry fail
/// the same way with no way forward.
fn validate_root_session_id(root_session_id: &str) -> Result<(), SwarmError> {
    let valid = Uuid::parse_str(root_session_id)
        .is_ok_and(|id| id.get_version() == Some(uuid::Version::SortRand));
    if valid {
        return Ok(());
    }
    Err(SwarmError::invalid_input("rootSessionId must be a UUIDv7")
        .with_details(json!({ "field": "rootSessionId" })))
}

/// A retried create must address the same environment identity; changing the
/// kind or the explicit environment id is a real identity conflict.
fn check_environment_identity(
    row: &EnvironmentRef,
    command: &CreateSessionCommand,
) -> Result<(), SwarmError> {
    let conflict = |field: &str| {
        SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::IdentityConflict,
            "logicalId already exists with a different environment",
        )
        .with_details(json!({ "field": field }))
    };
    if row.kind != command.environment {
        return Err(conflict("environment"));
    }
    if let (Some(bound), Some(requested)) = (row.id.as_deref(), command.environment_id.as_deref()) {
        if bound != requested {
            return Err(conflict("environment.environment_id"));
        }
    }
    Ok(())
}

/// Clone a create command with the resolved saved-agent fields.
fn with_effective_agent(
    command: &CreateSessionCommand,
    model: Option<String>,
    instructions: Option<String>,
    mcp_tools: Vec<McpToolSpec>,
) -> CreateSessionCommand {
    let mut effective = command.clone();
    effective.model = model;
    effective.instructions = instructions;
    effective.mcp_tools = mcp_tools;
    effective.saved_agent = None;
    effective
}
