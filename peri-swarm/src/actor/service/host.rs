//! ACP 宿主装配、环境绑定与关停。

use super::create::create_recovery_failure;
use super::*;
use uuid::Uuid;

impl AcpSwarmService {
    /// Attach (or confirm) the live host for `logical_id`.
    ///
    /// The attachment itself runs in one shared initialization task: concurrent
    /// interactions after a host loss join the same task, and dropping the
    /// caller's future does not cancel it. A failure ends the stream generation
    /// with an explicit `host_gone` gap, because a failed replacement cannot
    /// guarantee a continuous generation; the subscriber reconnects from its
    /// last persisted `seq` instead of waiting for a frame that can never
    /// arrive.
    pub async fn ensure_live(&self, logical_id: &LogicalId) -> Result<bool, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        // A cold key takes the directory's admission before any store read or
        // assembly; a live key and every control command skip it. The slot is
        // released as soon as this attach returns, before any turn runs.
        let _admission = self.admit_cold_key(logical_id).await?;
        // A live ordinary host is its own proof: no task, no gate.
        if self
            .slot_for(logical_id)
            .is_some_and(|runtime| runtime.vault.is_none())
        {
            self.reconcile_ownerless_turns(logical_id).await?;
            return Ok(true);
        }
        let Some(this) = self.self_arc() else {
            // Not owned through an `Arc`: the initialization gate cannot spawn
            // a task, so keep the serialized inline path (standalone tests and
            // the Cluster builder assembled by `SessionFactory::executor`).
            let _structure = self.structure.lock().await;
            return self.ensure_live_locked(logical_id).await;
        };
        let gate = Arc::clone(&this.live_init);
        let tasks = Arc::clone(&this.tasks);
        let budget = this.init_wait_budget();
        let key = logical_id.clone();
        gate.run(
            budget,
            false,
            move || {
                let this = Arc::clone(&this);
                async move {
                    // The init task takes the structure lock itself: `create`
                    // holds it and calls `ensure_live_locked` directly, so a
                    // re-lock here would deadlock.
                    let _structure = this.structure.lock().await;
                    this.ensure_live_locked(&key).await
                }
            },
            move |future, publish| spawn_init_task(&tasks, future, publish),
        )
        .await
    }

    /// The attach body; the caller holds [`Self::structure`].
    pub(super) async fn ensure_live_locked(
        &self,
        logical_id: &LogicalId,
    ) -> Result<bool, SwarmError> {
        match self.ensure_live_body(logical_id).await {
            Ok(live) => Ok(live),
            Err(error) => {
                self.end_hub(logical_id.as_str(), crate::domain::GapReason::HostGone);
                Err(error)
            }
        }
    }

    async fn ensure_live_body(&self, logical_id: &LogicalId) -> Result<bool, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        if self.is_retired() {
            return Err(Self::generation_closed());
        }
        let current = self.slot_for(logical_id);
        if current
            .as_ref()
            .is_some_and(|runtime| runtime.vault.is_none())
        {
            // #732: a live runtime can still own a persistent open turn whose
            // terminal write failed. The slot and the in-memory turn are the
            // ownership proof; both empty means this host cannot be executing
            // it, so settle it before a new turn is admitted.
            self.reconcile_ownerless_turns(logical_id).await?;
            return Ok(true);
        }
        if self.config.vaults.stops.get(logical_id.as_str()).is_some() {
            return Err(stop_unconfirmed());
        }
        let current = self.slot_for(logical_id);
        if current
            .as_ref()
            .is_some_and(|runtime| runtime.vault.is_none())
        {
            return Ok(true);
        }
        let Some(row) = self
            .store
            .swarm_get_session(logical_id.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?
        else {
            return Ok(false);
        };
        if is_vault_session(&row) {
            return self
                .ensure_vault_live(&row, current.as_ref(), logical_id)
                .await;
        }
        let interrupted =
            crate::service::persisted_turn_resume_required(self.store.as_ref(), &row).await?;
        let model = self.resolve_model(row.model.as_deref())?;
        let workspace = self.reattach_workspace(&row).await?;
        let hub = self.hub_for(logical_id.as_str());
        let log = Arc::new(
            ItemLog::new(
                logical_id.as_str(),
                Arc::clone(&self.store),
                hub.sender(),
                hub.tail(),
            )
            .with_approval_declarations(&row.mcp_tools),
        );
        let config = self.child_config(
            PathBuf::from(&row.cwd),
            model,
            row.instructions.clone(),
            row.mcp_tools.clone(),
            workspace,
            row.root_session_id.clone(),
        );
        let child = if interrupted {
            AcpChild::attach_interrupted(config, log.clone()).await
        } else {
            AcpChild::attach(config, log.clone()).await
        }
        .map_err(|error| {
            tracing::warn!(
                logical_id = logical_id.as_str(),
                root_session_id = %row.root_session_id,
                error = %error,
                "swarm ACP reattach failed"
            );
            child_error(error)
        })?;
        if child.session_id() != row.root_session_id {
            let shutdown = child.shutdown().await;
            tracing::warn!(
                logical_id = logical_id.as_str(),
                expected = %row.root_session_id,
                report = shutdown.report,
                "session/load returned a different session identity"
            );
            return Err(SwarmError::upstream_unavailable("session_id_mismatch"));
        }
        // The generation closed while this attach was running. The close path
        // waits on `structure`, so this host is the abandoned initialization's
        // result: stop it with a proof instead of publishing a host nobody may
        // use. `slice C1` records the same report as a durable blocker.
        if self.is_retired() {
            let shutdown = child.shutdown().await;
            if !shutdown.complete {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    report = shutdown.report,
                    "a retired generation's host did not stop completely"
                );
            }
            return Err(Self::generation_closed());
        }
        let runtime = Arc::new(SessionRuntime::new(Arc::new(child), log));
        self.publish_runtime(Arc::clone(&runtime));
        tracing::info!(
            logical_id = logical_id.as_str(),
            root_session_id = %row.root_session_id,
            "swarm reattached the persisted session"
        );
        Ok(true)
    }

    /// 重新核对原 workspace 绑定，不启动 worker，也不为旧会话重新登记沙箱。
    pub(super) async fn reattach_workspace(
        &self,
        row: &SwarmSessionRow,
    ) -> Result<Option<SandboxMcpBinding>, SwarmError> {
        if row.environment.kind == EnvironmentKind::None {
            return Ok(None);
        }
        let Some(env_id) = row.environment.id.as_deref() else {
            return Err(environment_not_bound_error());
        };
        let bound = self
            .store
            .swarm_get_binding(env_id)
            .await
            .map_err(|error| store_failure("get_binding", error))?
            .ok_or_else(environment_not_bound_error)?;
        let client = self.config.sandbox.as_ref().ok_or_else(|| {
            SwarmError::new(
                ErrorKind::Unavailable,
                ErrorCode::UpstreamUnavailable,
                "openai_hosted requires the sandbox service",
            )
            .with_details(json!({
                "field": "environment",
                "operation": "sandbox_bridge_unconfigured",
                "reason": "PERI_SWARM_SANDBOX_BASE_URL is not set",
            }))
        })?;
        Ok(Some(Self::registered_workspace(client, &bound).await?))
    }

    async fn registered_workspace(
        client: &SandboxClient,
        bound: &SwarmBindingRow,
    ) -> Result<SandboxMcpBinding, SwarmError> {
        let binding = client
            .registered_binding(&bound.logical_env_id, &bound.sandbox_id)
            .await
            .map_err(sandbox_bridge_error)?;
        if binding.workspace_path != Path::new(&bound.workspace_path) {
            return Err(SwarmError::upstream_unavailable("sandbox_binding_changed"));
        }
        Ok(binding)
    }

    pub async fn shutdown(&self, logical_id: &LogicalId) -> Option<ChildShutdown> {
        self.stop_runtime(logical_id).await
    }

    /// 宿主替换：结算旧审批并退役旧日志，再停止宿主；hub 保留给下一代。
    ///
    /// 顺序是契约的一部分：审批结算行仍要经旧 `ItemLog` 写入，所以必须先
    /// `invalidate_approvals` 再 `retire`；反过来结算行会被拒绝。
    pub(super) async fn shutdown_for_replacement(
        &self,
        logical_id: &LogicalId,
    ) -> Option<ChildShutdown> {
        self.stop_runtime(logical_id).await
    }

    async fn stop_runtime(&self, logical_id: &LogicalId) -> Option<ChildShutdown> {
        if self.ensure_key(logical_id.as_str()).is_err() {
            return None;
        }
        let runtime = {
            let mut slot = self.slot.lock();
            if slot.as_ref()?.vault.is_some() {
                return None; // 专用宿主只能经双侧 stop 路径关停。
            }
            slot.take()?
        };
        // No answer can reach a host that is going away: settle first so the
        // durable log and `sessions.retrieve` agree that the id is dead. A
        // store failure is logged: the runtime is already gone, and the
        // durable pending row is settled by actor recovery.
        if let Err(error) = runtime
            .log
            .invalidate_approvals(crate::domain::SettlementReason::ActorLost)
            .await
        {
            tracing::warn!(
                logical_id = logical_id.as_str(),
                error = %error,
                "swarm approval invalidation on shutdown was not persisted"
            );
        }
        // 迟到的 reader 通知属于旧代次：退役后不得再写库或广播到保留的 hub。
        runtime.log.retire();
        Some(runtime.child.shutdown().await)
    }

    /// Stop every live host. Tests call this before dropping the service so no
    /// host task outlives its session store.
    ///
    /// The caller that owns the stop scope must call
    /// [`Self::retire_vault_hosts`] first: this method fans out stops but does
    /// not close Vault admission, so a stop would race a new admission.
    pub async fn shutdown_all(&self) -> Vec<ChildShutdown> {
        let mut reports = self.shutdown_vault_hosts().await;
        for runtime in self.take_ordinary_runtimes().await {
            if let Err(error) = runtime
                .log
                .invalidate_approvals(crate::domain::SettlementReason::ActorLost)
                .await
            {
                tracing::warn!(
                    error = %error,
                    "swarm approval invalidation on shutdown was not persisted"
                );
            }
            runtime.log.retire();
            reports.push(runtime.child.shutdown().await);
        }
        reports
    }

    /// `shutdown_all` plus the turn settlement a process exit needs.
    ///
    /// Like [`Self::shutdown_all`], the caller must retire Vault admission
    /// ([`Self::retire_vault_hosts`]) before this call; the settlement below
    /// assumes no new host can be admitted while the fan-out runs.
    ///
    /// Mini closes the state store right after this call, so a background turn
    /// must not be left to write its terminal into a closed pool. Closing each
    /// child normally fails the in-flight prompt, which writes the real
    /// terminal; the wait for that is bounded by `grace`. A terminal retained
    /// from an earlier failed write is retried before the synthetic settlement.
    /// Anything still open is settled as `host_exited`, so with a writable store
    /// a clean SIGTERM leaves no `running + in_progress` (#730).
    pub async fn shutdown_all_and_settle(&self, grace: Duration) -> Vec<ChildShutdown> {
        // Close the accepted-but-still-running window first: a managed commit
        // must finish its persistent writes, and a turn job must observe the
        // host close, before the store is released.
        let remaining = self.drain_tasks(grace).await;
        if remaining > 0 {
            tracing::warn!(
                logical_id = self.key.as_ref().map_or("<standalone>", |key| key.as_str()),
                remaining,
                "swarm managed tasks did not finish within the shutdown grace"
            );
        }
        let deadline = tokio::time::Instant::now() + grace;
        let mut reports = self.shutdown_vault_hosts().await;
        let runtimes = self.take_ordinary_runtimes().await;
        for runtime in &runtimes {
            if let Err(error) = runtime
                .log
                .invalidate_approvals(crate::domain::SettlementReason::ActorLost)
                .await
            {
                tracing::warn!(
                    logical_id = %runtime.log.logical_id(),
                    error = %error,
                    "swarm approval invalidation on shutdown was not persisted"
                );
            }
            // 进程要退出：旧代次的迟到通知不得写进即将关闭的 store。
            runtime.log.retire();
        }
        for runtime in &runtimes {
            reports.push(runtime.child.shutdown().await);
        }
        // Let the prompt tasks observe the closed transport and write their own
        // terminal; a timed-out turn is settled below instead of being lost.
        for runtime in &runtimes {
            let mut slot = runtime.gate.subscribe();
            if tokio::time::timeout_at(deadline, slot.wait_for(Option::is_none))
                .await
                .is_err()
            {
                tracing::warn!(
                    logical_id = %runtime.log.logical_id(),
                    "swarm turn did not close within the shutdown grace; settling it"
                );
            }
        }
        for runtime in &runtimes {
            let logical_id = runtime.log.logical_id();
            // A turn that already finished but could not write its terminal is
            // owed a real outcome. Persist it before the synthetic settlement
            // below, which would otherwise overwrite `completed` with
            // `host_exited` (#732).
            {
                let _terminal = runtime.log.lock_terminal().await;
                if let Err(error) = runtime.log.retry_pending_terminal_locked().await {
                    tracing::warn!(
                        logical_id,
                        error = %error,
                        "swarm shutdown could not write the retained turn terminal"
                    );
                }
            }
            match self.store.swarm_get_session(logical_id).await {
                Ok(Some(row)) => {
                    if let Err(error) = crate::service::settle_ownerless_turns(
                        self.store.as_ref(),
                        &row,
                        crate::service::TurnSettlement::HostExited,
                        false,
                    )
                    .await
                    {
                        tracing::warn!(
                            logical_id,
                            error = %error,
                            "swarm shutdown could not settle the interrupted turn"
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    logical_id,
                    error = %error,
                    "swarm shutdown could not read the session for settlement"
                ),
            }
        }
        reports
    }

    /// Resolve the session environment and bind its workspace (S8a3a).
    ///
    /// `none` never contacts the sandbox service. `openai_hosted` requires a
    /// configured service;
    /// a caller-supplied `environment_id` must already exist in
    /// `swarm_bindings`, and an anonymous environment mints `env_<uuid>`. The
    /// reservation writes no credential: the outer service token stays in the
    /// deployment configuration and the inner token never leaves the service.
    pub(super) async fn bind_environment(
        &self,
        command: &CreateSessionCommand,
    ) -> Result<(EnvironmentRef, Option<(SandboxMcpBinding, SwarmBindingRow)>), SwarmError> {
        if command.environment == EnvironmentKind::None {
            return Ok((EnvironmentRef::none(), None));
        }

        // The injected entry owns the ACP `workspace` name. A caller using the
        // same label is a real duplicate, not a policy refusal; fail before
        // touching the bridge so no reservation is leaked.
        if let Some(tool) = command
            .mcp_tools
            .iter()
            .find(|tool| tool.server_label == WORKSPACE_MCP_SERVER_NAME)
        {
            return Err(SwarmError::new(
                ErrorKind::Conflict,
                ErrorCode::IdentityConflict,
                "server_label \"workspace\" is already bound to the session workspace",
            )
            .with_details(json!({
                "field": "tools",
                "serverLabel": tool.server_label,
                "reason": "duplicate_server_label",
            })));
        }

        let client = self.config.sandbox.as_ref().ok_or_else(|| {
            SwarmError::new(
                ErrorKind::Unavailable,
                ErrorCode::UpstreamUnavailable,
                "openai_hosted requires the sandbox service",
            )
            .with_details(json!({
                "field": "environment",
                "operation": "sandbox_bridge_unconfigured",
                "reason": "PERI_SWARM_SANDBOX_BASE_URL is not set",
            }))
        })?;

        let (logical_env_id, existing) = match command.environment_id.as_deref() {
            Some(requested) => {
                if !crate::sandbox::is_valid_logical_env_id(requested) {
                    return Err(SwarmError::invalid_input(
                        "environment.environment_id must match [A-Za-z0-9][A-Za-z0-9._-]{0,127}",
                    )
                    .with_details(json!({
                        "field": "environment.environment_id",
                        "received": requested,
                    })));
                }
                let bound = self
                    .store
                    .swarm_get_binding(requested)
                    .await
                    .map_err(|error| store_failure("get_binding", error))?;
                let bound = bound.ok_or_else(|| {
                    SwarmError::invalid_input(
                        "environment.environment_id is not bound in this deployment",
                    )
                    .with_details(json!({
                        "field": "environment.environment_id",
                        "received": requested,
                        "reason": "not_bound",
                    }))
                })?;
                (requested.to_owned(), Some(bound))
            }
            None => (format!("env_{}", Uuid::now_v7()), None),
        };

        if let Some(mut bound) = existing {
            let workspace = Self::registered_workspace(client, &bound).await?;
            bound.logical_id = command.logical_id.as_str().to_owned();
            return Ok((
                EnvironmentRef {
                    kind: EnvironmentKind::OpenAiHosted,
                    id: Some(logical_env_id),
                },
                Some((workspace, bound)),
            ));
        }
        let reservation = client
            .reserve(&logical_env_id)
            .await
            .map_err(sandbox_bridge_error)?;
        let workspace_root = reservation
            .binding
            .workspace_path
            .parent()
            .map_or_else(String::new, |path| path.to_string_lossy().into_owned());
        let binding = SwarmBindingRow {
            logical_env_id: logical_env_id.clone(),
            logical_id: command.logical_id.as_str().to_owned(),
            sandbox_id: reservation.binding.sandbox_id.clone(),
            workspace_path: reservation
                .binding
                .workspace_path
                .to_string_lossy()
                .into_owned(),
            sandbox_root: workspace_root,
            settings_profile: None,
            token_file: None,
            last_run_id: reservation.run_id,
            last_used_at: reservation
                .last_used_at
                .unwrap_or_else(peri_time::now_utc_rfc3339),
        };

        Ok((
            EnvironmentRef {
                kind: EnvironmentKind::OpenAiHosted,
                id: Some(logical_env_id),
            },
            Some((reservation.binding, binding)),
        ))
    }

    pub(super) async fn spawn_runtime(
        &self,
        request: SpawnRequest<'_>,
    ) -> Result<Arc<SessionRuntime>, SwarmError> {
        let hub = self.hub_for(request.logical_id.as_str());
        let log = Arc::new(
            ItemLog::new(
                request.logical_id.as_str(),
                Arc::clone(&self.store),
                hub.sender(),
                hub.tail(),
            )
            .with_approval_declarations(request.mcp_tools),
        );
        let root_session_id = request.root_session_id;
        let config = self.child_config(
            request.cwd.to_path_buf(),
            request.model,
            request.instructions,
            request.mcp_tools.to_vec(),
            request.workspace.cloned(),
            root_session_id.clone(),
        );
        let child = AcpChild::spawn(config, Arc::clone(&log))
            .await
            .map_err(|error| {
                tracing::warn!(
                    logical_id = request.logical_id.as_str(),
                    error = %error,
                    "swarm ACP host assembly failed"
                );
                child_error(error)
            })?;
        if child.session_id() != root_session_id {
            let shutdown = child.shutdown().await;
            tracing::warn!(
                logical_id = request.logical_id.as_str(),
                expected = %root_session_id,
                report = shutdown.report,
                "reserved root session id was not honored"
            );
            return Err(SwarmError::upstream_unavailable("session_id_mismatch"));
        }
        Ok(Arc::new(SessionRuntime::new(Arc::new(child), log)))
    }

    /// Reconcile a create that was interrupted after its row was persisted.
    ///
    /// The row's `root_session_id` is the only identity this path may use. The
    /// row stays `Creating` until a host is live, so an interrupted attempt is
    /// visible instead of being mistaken for an idle session.
    /// Returns the runtime when the caller still owes the initial turn; the
    /// turn runs outside the structure lock.
    pub(super) async fn recover_creating_row(
        &self,
        command: &CreateSessionCommand,
        row: &SwarmSessionRow,
        model: Option<String>,
    ) -> Result<Option<Arc<SessionRuntime>>, SwarmError> {
        let runtime = self.live_for_creating_row(command, row, model).await?;
        // Durable progress, not the row copy: an attach can race an interaction
        // that is already appending items.
        let last_seq = self.last_seq(&command.logical_id).await?;
        // A concurrent interaction may already own a turn on the attached host;
        // promoting it to `idle` would hide that turn from `GET /sessions`.
        let live_state = if runtime.is_running() {
            SessionState::Running
        } else {
            SessionState::Idle
        };
        self.store
            .swarm_update_session(SwarmSessionUpdate {
                logical_id: row.logical_id.clone(),
                state: live_state,
                last_item_seq: last_seq,
                last_activity_at: peri_time::now_utc_rfc3339(),
            })
            .await
            .map_err(|error| store_failure("update_session", error))?;
        // The initial input runs at most once: a persisted item means the
        // interrupted attempt already recorded it, so replaying it here would
        // duplicate the user message and its turn. The caller owns the actual
        // acceptance, outside the structure lock.
        Ok((last_seq == 0).then_some(runtime))
    }

    /// Attach to the persisted root id, and only create the Peri session when
    /// the interrupted attempt provably never reached `session/new`.
    ///
    /// `session/new` reusing an existing id is refused by the host (`-32010`),
    /// so a failed create is followed by one more attach before the failure is
    /// reported. Every failure keeps the row `Creating`.
    pub(super) async fn live_for_creating_row(
        &self,
        command: &CreateSessionCommand,
        row: &SwarmSessionRow,
        model: Option<String>,
    ) -> Result<Arc<SessionRuntime>, SwarmError> {
        let attach_error = match self.ensure_live_locked(&command.logical_id).await {
            Ok(true) => {
                return self
                    .runtime(&command.logical_id)
                    .map_err(|_| SwarmError::upstream_unavailable("session_not_live"));
            }
            Ok(false) => return Err(SwarmError::unknown_agent(command.logical_id.as_str())),
            Err(error) => error,
        };
        if is_vault_session(row) {
            return Err(attach_error);
        }
        tracing::warn!(
            logical_id = command.logical_id.as_str(),
            root_session_id = %row.root_session_id,
            error = %attach_error,
            "swarm interrupted create could not attach the persisted session"
        );
        let workspace = self.reattach_workspace(row).await?;
        let spawn_error = match self
            .spawn_runtime(SpawnRequest {
                logical_id: &command.logical_id,
                cwd: Path::new(&row.cwd),
                model,
                instructions: row.instructions.clone(),
                mcp_tools: &row.mcp_tools,
                workspace: workspace.as_ref(),
                root_session_id: row.root_session_id.clone(),
            })
            .await
        {
            Ok(runtime) => {
                self.publish_runtime(Arc::clone(&runtime));
                return Ok(runtime);
            }
            Err(error) => error,
        };
        // The interrupted attempt may have created the session before dying;
        // the attach that just failed can succeed once the store settles.
        match self.ensure_live_locked(&command.logical_id).await {
            Ok(true) => self
                .runtime(&command.logical_id)
                .map_err(|_| SwarmError::upstream_unavailable("session_not_live")),
            _ => Err(create_recovery_failure(row, &attach_error, &spawn_error)),
        }
    }
}
