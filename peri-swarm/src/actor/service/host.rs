//! ACP 宿主装配、环境绑定与关停。

use super::*;

impl AcpSwarmService {
    pub async fn ensure_live(&self, logical_id: &LogicalId) -> Result<bool, SwarmError> {
        let current = self.sessions.lock().get(logical_id.as_str()).cloned();
        if current
            .as_ref()
            .is_some_and(|runtime| runtime.vault.is_none())
        {
            return Ok(true);
        }
        let _attach = self.attach_lock.lock().await;
        if self.config.vaults.stops.get(logical_id.as_str()).is_some() {
            return Err(stop_unconfirmed());
        }
        let current = self.sessions.lock().get(logical_id.as_str()).cloned();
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
                hub.sender.clone(),
                hub.tail,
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
        let runtime = Arc::new(SessionRuntime::new(Arc::new(child), log, hub.sender));
        self.sessions
            .lock()
            .insert(row.logical_id, Arc::clone(&runtime));
        tracing::info!(
            logical_id = logical_id.as_str(),
            root_session_id = %row.root_session_id,
            "swarm reattached the persisted session"
        );
        Ok(true)
    }

    /// 从持久化记录恢复 workspace 绑定。缺少绑定时直接失败，不为旧会话
    /// 分配新 workspace；Bun 的 `reserve` 复用既有 sandbox，不启动 SRT。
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
                "openai_hosted requires the Bun sandbox bridge",
            )
            .with_details(json!({
                "field": "environment",
                "operation": "sandbox_bridge_unconfigured",
                "reason": "PERI_SWARM_BUN_BASE_URL is not set",
            }))
        })?;
        if client.is_native_v1() {
            let binding = client
                .start_native(env_id, &bound.sandbox_id)
                .await
                .map_err(sandbox_bridge_error)?;
            if binding.workspace_path != Path::new(&bound.workspace_path) {
                return Err(SwarmError::upstream_unavailable("sandbox_binding_changed"));
            }
            return Ok(Some(binding));
        }
        if let Some(seed) = crate::service::environment_application::attach_seeded(
            self.store.as_ref(),
            client,
            &bound,
        )
        .await?
        {
            return Ok(Some(seed));
        }
        let reservation = client.reserve(env_id).await.map_err(sandbox_bridge_error)?;
        let same_sandbox = reservation.binding.sandbox_id == bound.sandbox_id;
        let same_workspace = reservation.binding.workspace_path.as_os_str()
            == std::ffi::OsStr::new(&bound.workspace_path);
        if !same_sandbox || !same_workspace {
            tracing::warn!(
                logical_env_id = env_id,
                stored_sandbox = %bound.sandbox_id,
                bridge_sandbox = %reservation.binding.sandbox_id,
                "swarm reattach refused a changed sandbox binding"
            );
            return Err(SwarmError::upstream_unavailable("sandbox_binding_changed"));
        }
        Ok(Some(reservation.binding))
    }

    pub(super) async fn wake_native_workspace(
        &self,
        row: &SwarmSessionRow,
    ) -> Result<(), SwarmError> {
        if row.environment.kind != EnvironmentKind::None
            && self
                .config
                .sandbox
                .as_ref()
                .is_some_and(crate::sandbox::BunSandboxClient::is_native_v1)
        {
            self.reattach_workspace(row).await?;
        }
        Ok(())
    }

    pub async fn shutdown(&self, logical_id: &LogicalId) -> Option<ChildShutdown> {
        let runtime = {
            let mut sessions = self.sessions.lock();
            if sessions.get(logical_id.as_str())?.vault.is_some() {
                return None; // 专用宿主只能经双侧 stop 路径关停。
            }
            sessions.remove(logical_id.as_str())?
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
        Some(runtime.child.shutdown().await)
    }

    /// Stop every live host. Tests call this before dropping the service so no
    /// host task outlives its session store.
    pub async fn shutdown_all(&self) -> Vec<ChildShutdown> {
        let mut reports = self.shutdown_vault_hosts().await;
        let runtimes: Vec<_> = {
            let mut sessions = self.sessions.lock();
            let ordinary: Vec<_> = sessions
                .iter()
                .filter(|(_, rt)| rt.vault.is_none())
                .map(|(id, _)| id.clone())
                .collect();
            ordinary
                .into_iter()
                .filter_map(|id| sessions.remove(&id))
                .collect()
        };
        for runtime in runtimes {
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
            reports.push(runtime.child.shutdown().await);
        }
        reports
    }

    /// Resolve the session environment and reserve its Bun workspace (S8a3a).
    ///
    /// `none` never contacts Bun. `openai_hosted` requires a configured bridge;
    /// a caller-supplied `environment_id` must already exist in
    /// `swarm_bindings`, and an anonymous environment mints `env_<uuid>`. The
    /// reservation writes no credential: the outer Bun token stays in the
    /// deployment configuration and the inner token never leaves Bun.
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
                "openai_hosted requires the Bun sandbox bridge",
            )
            .with_details(json!({
                "field": "environment",
                "operation": "sandbox_bridge_unconfigured",
                "reason": "PERI_SWARM_BUN_BASE_URL is not set",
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

        if !client.is_native_v1() {
            if let Some(binding) = existing.as_ref() {
                if let Some(seed) = crate::service::environment_application::attach_seeded(
                    self.store.as_ref(),
                    client,
                    binding,
                )
                .await?
                {
                    let mut binding = binding.clone();
                    binding.logical_id = command.logical_id.as_str().to_owned();
                    binding.last_used_at = peri_time::now_utc_rfc3339();
                    return Ok((
                        EnvironmentRef {
                            kind: EnvironmentKind::OpenAiHosted,
                            id: Some(logical_env_id),
                        },
                        Some((seed, binding)),
                    ));
                }
            }
        }

        let reservation = if client.is_native_v1() {
            let id = match &existing {
                Some(bound) => bound.sandbox_id.clone(),
                None => {
                    client
                        .reserve(&logical_env_id)
                        .await
                        .map_err(sandbox_bridge_error)?
                        .binding
                        .sandbox_id
                }
            };
            crate::sandbox::SandboxReservation {
                binding: client
                    .start_native(&logical_env_id, &id)
                    .await
                    .map_err(sandbox_bridge_error)?,
                run_id: None,
                last_used_at: None,
                state: crate::sandbox::SandboxBridgeState::Ready,
            }
        } else {
            client
                .reserve(&logical_env_id)
                .await
                .map_err(sandbox_bridge_error)?
        };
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
                hub.sender.clone(),
                hub.tail,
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
        Ok(Arc::new(SessionRuntime::new(
            Arc::new(child),
            log,
            hub.sender,
        )))
    }

    /// Reconcile a create that was interrupted after its row was persisted.
    ///
    /// The row's `root_session_id` is the only identity this path may use. The
    /// row stays `Creating` until a host is live, so an interrupted attempt is
    /// visible instead of being mistaken for an idle session.
    pub(super) async fn recover_creating_row(
        &self,
        command: &CreateSessionCommand,
        row: &SwarmSessionRow,
        model: Option<String>,
    ) -> Result<CreateSessionResult, SwarmError> {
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
        // duplicate the user message and its turn.
        let mut pending_initial = None;
        if last_seq == 0 {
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
        }
        let session = self.view_by_id(&command.logical_id).await?;
        Ok(CreateSessionResult {
            session,
            created: false,
            pending_initial,
        })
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
        let attach_error = match self.ensure_live(&command.logical_id).await {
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
                self.sessions
                    .lock()
                    .insert(row.logical_id.clone(), Arc::clone(&runtime));
                return Ok(runtime);
            }
            Err(error) => error,
        };
        // The interrupted attempt may have created the session before dying;
        // the attach that just failed can succeed once the store settles.
        match self.ensure_live(&command.logical_id).await {
            Ok(true) => self
                .runtime(&command.logical_id)
                .map_err(|_| SwarmError::upstream_unavailable("session_not_live")),
            _ => Err(create_recovery_failure(row, &attach_error, &spawn_error)),
        }
    }
}
