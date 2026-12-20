//! ACP 宿主装配、环境绑定与关停。

use super::*;
use crate::actor::runtime::SessionEntry;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttachIntent {
    ExistingOnly,
    ValidatedCreateRetry,
}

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
        // A live ordinary host is its own proof: no task, no gate, no admission.
        if self
            .slot_for(logical_id)
            .is_some_and(|runtime| runtime.vault.is_none() && !runtime.artifact_refresh_due())
        {
            self.reconcile_ownerless_turns(logical_id).await?;
            return Ok(true);
        }
        let Some(this) = self.self_arc() else {
            // Not owned through an `Arc`: the initialization gate cannot spawn
            // a task. Standalone callers use the serialized inline path.
            let _admission = self.admit_cold_key(logical_id).await?;
            let _structure = self.structure.lock().await;
            return self.ensure_live_locked(logical_id).await;
        };
        // 先在本调用方的栈上等名额：若调用方在排队时全部离开，队列位置随 future
        // 一起释放。取得的名额再移交共享初始化任务，调用方放弃不会提前释放容量。
        // 始终先取得同键共享的名额。检查初始化状态后再加入有竞态，
        // 上一轮若恰好失败，当前调用者就会启动下一轮，仍需受容量限制。
        let admission = self.admit_cold_key(logical_id).await?;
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
                    // The initialization task, not the caller's stack, owns the
                    // cold-key slot while the host is assembling.
                    let _admission = admission;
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
        self.attach_locked(logical_id, AttachIntent::ExistingOnly)
            .await
    }

    async fn attach_locked(
        &self,
        logical_id: &LogicalId,
        intent: AttachIntent,
    ) -> Result<bool, SwarmError> {
        match self.ensure_live_body(logical_id, intent).await {
            Ok(live) => Ok(live),
            Err(error) => {
                self.end_hub(logical_id.as_str(), crate::domain::GapReason::HostGone);
                Err(error)
            }
        }
    }

    // The Mini cron clock belongs to the current host, including Vault hosts.
    pub(super) async fn can_refresh_artifacts(
        &self,
        runtime: &SessionRuntime,
        id: &LogicalId,
    ) -> bool {
        runtime.can_refresh_artifacts(id).await
            && (!self.config.capability_profile.drive_cron_tick()
                || runtime.cron_activity(id).await == Some(false))
    }

    async fn ensure_live_body(
        &self,
        logical_id: &LogicalId,
        intent: AttachIntent,
    ) -> Result<bool, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        if self.is_retired() {
            return Err(Self::generation_closed());
        }
        self.confirm_pending_stop(logical_id).await?;
        let current = self.slot_for(logical_id);
        if let Some(runtime) = current.as_ref().filter(|runtime| runtime.vault.is_none()) {
            self.reconcile_ownerless_turns(logical_id).await?;
            if !runtime.artifact_refresh_due() {
                return Ok(true);
            }
            // Serialize replacement with turn admission. A running turn or
            // pending approval must retain its original host and token.
            let _admission = runtime.gate.admission().lock().await;
            if !self.can_refresh_artifacts(runtime, logical_id).await {
                return Ok(true);
            }
            self.require_current_runtime(logical_id, runtime)?;
            if let Some(report) = self.shutdown_for_replacement(logical_id).await {
                if let Some(reason) = super::retirement::first_incomplete_report(&[report]) {
                    return Err(super::retirement::stop_unconfirmed_error(
                        logical_id, None, reason,
                    ));
                }
            }
        }
        if self.config.vaults.stops.get(logical_id.as_str()).is_some() {
            return Err(stop_unconfirmed());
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
        let entry = if interrupted {
            SessionEntry::Interrupted
        } else if intent == AttachIntent::ValidatedCreateRetry
            && row.state == SessionState::Creating
        {
            SessionEntry::RecoverCreating
        } else {
            SessionEntry::Resume
        };
        // A legacy caller declaration must never be promoted to a trusted
        // internal MCP, even on deployments with artifacts disabled.
        let mut tools = row.mcp_tools;
        Self::filter_legacy_artifacts(logical_id, &mut tools);
        let runtime = self
            .spawn_runtime(SpawnRequest {
                entry,
                logical_id,
                cwd: Path::new(&row.cwd),
                model,
                instructions: row.instructions,
                mcp_tools: &tools,
                workspace: workspace.as_ref(),
                root_session_id: row.root_session_id.clone(),
            })
            .await?;
        self.publish_runtime(Arc::clone(&runtime));
        tracing::info!(
            logical_id = logical_id.as_str(),
            root_session_id = %row.root_session_id,
            "swarm reattached the persisted session"
        );
        Ok(true)
    }

    pub(super) fn filter_legacy_artifacts(id: &LogicalId, tools: &mut Vec<McpToolSpec>) {
        tools.retain(|tool| {
            let reserved = tool
                .server_label
                .eq_ignore_ascii_case(crate::artifacts::mcp::SERVER_CONFIG_NAME);
            if reserved {
                tracing::warn!(
                    logical_id = id.as_str(),
                    "skipping saved caller declaration with reserved swarm_artifacts label"
                );
            }
            !reserved
        });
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

    /// Mutations and replacement hosts must never pass a previous generation
    /// whose stop was interrupted. The structural lock serializes retries.
    pub(super) async fn confirm_pending_stop(&self, id: &LogicalId) -> Result<(), SwarmError> {
        if self.stopping.lock().is_none() {
            return Ok(());
        }
        if let Some(report) = self.stop_runtime(id).await {
            if let Some(reason) = super::retirement::first_incomplete_report(&[report]) {
                return Err(super::retirement::stop_unconfirmed_error(id, None, reason));
            }
        }
        Ok(())
    }

    /// Stop the ordinary host of `logical_id`.
    pub(super) async fn stop_runtime(&self, logical_id: &LogicalId) -> Option<ChildShutdown> {
        if self.ensure_key(logical_id.as_str()).is_err() {
            return None;
        }
        let runtime = {
            let mut slot = self.slot.lock();
            let mut stopping = self.stopping.lock();
            if let Some(old) = stopping.as_ref() {
                Arc::clone(old)
            } else {
                let current = slot.as_ref()?;
                if current.has_vault() || current.log.logical_id() != logical_id.as_str() {
                    return None;
                }
                let current = slot.take()?;
                *stopping = Some(Arc::clone(&current));
                self.counters.host_stopped();
                current
            }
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
        let report = runtime.child.shutdown().await;
        if super::retirement::reports_complete(std::slice::from_ref(&report)) {
            let mut stopping = self.stopping.lock();
            if stopping
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &runtime))
            {
                stopping.take();
            }
        } else {
            self.end_hub(logical_id.as_str(), crate::domain::GapReason::HostGone);
        }
        Some(report)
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
    /// must not be left to write its terminal into a closed pool. The closing
    /// and settlement themselves are the shared retirement rule
    /// ([`Self::close_generation`] with `ProcessExit`); this method keeps only
    /// the caller-owned task drain and report projection.
    pub async fn shutdown_all_and_settle(&self, grace: Duration) -> Vec<ChildShutdown> {
        // Close the accepted-but-still-running window first: a managed commit
        // must finish its persistent writes, and a turn job must observe the
        // host close, before the store is released.
        let deadline = tokio::time::Instant::now() + grace;
        let remaining = self.drain_tasks(grace).await;
        if remaining > 0 {
            tracing::warn!(
                logical_id = self.key.as_ref().map_or("<standalone>", |key| key.as_str()),
                remaining,
                "swarm managed tasks did not finish within the shutdown grace"
            );
        }
        let Some(logical_id) = self.close_target_id() else {
            // A standalone executor may hold Vault hosts but no ordinary
            // runtime; there is no generation left to close.
            return self.shutdown_vault_hosts().await;
        };
        match self
            .close_generation(
                &logical_id,
                super::retirement::RetirementReason::ProcessExit,
                deadline.saturating_duration_since(tokio::time::Instant::now()),
            )
            .await
        {
            Ok(super::retirement::RetirementOutcome::Retired { reports }) => reports,
            Ok(super::retirement::RetirementOutcome::StopUnconfirmed { reports, blockers }) => {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    blockers = %blockers.describe(),
                    "swarm process exit left a host whose stop was not confirmed"
                );
                reports
            }
            Ok(super::retirement::RetirementOutcome::Blocked(blockers)) => {
                // Process exit never consults blockers; keep the diagnostic if
                // a future reason does.
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    blockers = %blockers.describe(),
                    "swarm process exit was unexpectedly blocked"
                );
                Vec::new()
            }
            Err(error) => {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    error = %error,
                    "swarm process exit could not read the generation"
                );
                Vec::new()
            }
        }
    }

    /// The generation this executor owns. Standalone executors derive it from
    /// the current runtime because they accept any key.
    pub(super) fn close_target_id(&self) -> Option<LogicalId> {
        self.key.clone().or_else(|| {
            let slot = self.slot.lock();
            let stopping = self.stopping.lock();
            slot.as_ref()
                .or(stopping.as_ref())
                .and_then(|runtime| LogicalId::parse(runtime.log.logical_id()).ok())
        })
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
        // Reserved labels belong to the gateway/host on every environment path,
        // including `none` which never touches the sandbox. Validate before the
        // early return and before any reservation so a caller cannot claim an
        // internal server name or leak a binding.
        for (index, tool) in command.mcp_tools.iter().enumerate() {
            crate::service::agents::ensure_mcp_server_label_available(
                &tool.server_label,
                &format!("tools[{index}].server_label"),
            )?;
        }

        if command.environment == EnvironmentKind::None {
            return Ok((EnvironmentRef::none(), None));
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
        let config = self.child_config(ChildSpec {
            logical_id: request.logical_id,
            cwd: request.cwd.to_path_buf(),
            model: request.model,
            instructions: request.instructions,
            mcp_tools: request.mcp_tools.to_vec(),
            workspace: request.workspace.cloned(),
            root_session_id: root_session_id.clone(),
        });
        let artifact_expires_at = config
            .artifacts_mcp
            .as_ref()
            .map(|binding| binding.token.expires_at());
        let child = AcpChild::open_session(config, Arc::clone(&log), request.entry)
            .await
            .map_err(|error| {
                tracing::warn!(
                    logical_id = request.logical_id.as_str(),
                    error = %error,
                    "swarm ACP host assembly failed"
                );
                child_error(error)
            })?;
        let mut runtime = SessionRuntime::new_counted(Arc::new(child), log, self.counters.clone());
        runtime.artifact_expires_at = artifact_expires_at;
        let runtime = Arc::new(runtime);
        let error = if runtime.child.session_id() != root_session_id {
            Some(SwarmError::upstream_unavailable("session_id_mismatch"))
        } else if self.is_retired() {
            Some(Self::generation_closed())
        } else {
            None
        };
        if let Some(error) = error {
            self.discard_unpublished(request.logical_id, runtime).await;
            return Err(error);
        }
        Ok(runtime)
    }

    /// The structural lock excludes other opens. Keep a strong reference before
    /// the first await, including when retirement overtakes session creation.
    pub(super) async fn discard_unpublished(&self, id: &LogicalId, runtime: Arc<SessionRuntime>) {
        *self.stopping.lock() = Some(runtime);
        if let Err(error) = self.confirm_pending_stop(id).await {
            tracing::warn!(logical_id = id.as_str(), %error, "unpublished host stop pending");
        }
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
    ) -> Result<Option<Arc<SessionRuntime>>, SwarmError> {
        if !self
            .attach_locked(&command.logical_id, AttachIntent::ValidatedCreateRetry)
            .await?
        {
            return Err(SwarmError::unknown_agent(command.logical_id.as_str()));
        }
        let runtime = self
            .runtime(&command.logical_id)
            .map_err(|_| SwarmError::upstream_unavailable("session_not_live"))?;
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
        Ok((last_seq == 0 || command.initial_input_id.is_some()).then_some(runtime))
    }
}
