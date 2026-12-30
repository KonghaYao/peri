//! Current-session reconcile after a committed effective MCP config snapshot (§8).
use super::AppliedReconcile;
use super::Arc;
use super::ClientStatus;
use super::McpClientPool;
use super::McpConnectionKey;
use super::McpControlError;
use super::McpControlRequest;
use super::McpControlResponse;
use super::McpControlStatus;
use super::McpReconcileOutcomeKind;
use super::McpTaskKey;
use super::OAuthStatus;
use super::Ordering;
use super::ServerSlot;
use peri_acp_types::mcp_control::{McpControlAction, McpReconcileApplyResult, McpReconcileTarget};
use peri_acp_types::plugin::ConfigSource;
use peri_acp_types::plugin::McpServerConfig;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

impl McpClientPool {
    pub(super) async fn reconcile_mcp(
        self: Arc<Self>,
        request: McpControlRequest,
        slot: Arc<ServerSlot>,
        session_id: String,
        name: String,
    ) -> Result<McpControlResponse, McpControlError> {
        let McpControlRequest::Reconcile {
            operation_id,
            target,
            ..
        } = request
        else {
            unreachable!("reconcile_mcp only handles Reconcile");
        };

        let fingerprint = target_fingerprint(&target);
        if let Some(previous) = self.previous_reconcile(&name, &operation_id, fingerprint)? {
            if previous.terminal_success {
                return Ok(already_applied_response(
                    session_id,
                    name,
                    operation_id,
                    previous,
                ));
            }
            // Same operation + same committed target: retry runtime apply only.
        }

        {
            let _admission = self.lifecycle_registration.lock();
            if !self.is_open() {
                return Err(McpControlError::new(
                    -32000,
                    "pool_closed",
                    "MCP pool is closing",
                ));
            }
        }

        match target {
            McpReconcileTarget::Upsert {
                config,
                project_shadowed,
            } => {
                self.reconcile_upsert(
                    slot,
                    session_id,
                    name,
                    operation_id,
                    fingerprint,
                    config,
                    project_shadowed,
                )
                .await
            }
            McpReconcileTarget::Remove => {
                self.reconcile_remove(slot, session_id, name, operation_id, fingerprint)
                    .await
            }
        }
    }

    /// 磁盘刷新适配：复用 `reconcile_upsert` 的单实例关闭/排空/启动语义；
    /// 刷新在预检阶段自行校验来源、策略与名称，不走 `McpControlRequest` 校验。
    pub(crate) async fn apply_upsert_for_refresh(
        self: Arc<Self>,
        slot: Arc<ServerSlot>,
        session_id: String,
        name: String,
        operation_id: String,
        config: McpServerConfig,
    ) -> Result<McpControlResponse, McpControlError> {
        let fingerprint = target_fingerprint(&McpReconcileTarget::Upsert {
            config: config.clone(),
            project_shadowed: false,
        });
        self.reconcile_upsert(
            slot,
            session_id,
            name,
            operation_id,
            fingerprint,
            config,
            false,
        )
        .await
    }

    // 私有实现：等待释放的 slot 与重试指纹都是调用方已有状态，抽结构体只会搬运字段。
    #[allow(clippy::too_many_arguments)]
    async fn reconcile_upsert(
        self: Arc<Self>,
        slot: Arc<ServerSlot>,
        session_id: String,
        name: String,
        operation_id: String,
        fingerprint: u64,
        mut config: McpServerConfig,
        project_shadowed: bool,
    ) -> Result<McpControlResponse, McpControlError> {
        if project_shadowed {
            let effective_source = self
                .configs
                .read()
                .get(&name)
                .and_then(|live| live.source.as_ref().map(source_label));
            let generation = self.catalog_generation.load(Ordering::Acquire);
            let record = AppliedReconcile {
                operation_id: operation_id.clone(),
                target_fingerprint: fingerprint,
                outcome: McpReconcileOutcomeKind::ProjectShadowed,
                status: McpControlStatus::Idle,
                generation,
                effective_source: effective_source.clone(),
                detail: Some("global saved; effective instance remains project-managed".into()),
                terminal_success: true,
            };
            self.store_reconcile(&name, record.clone());
            return Ok(reconcile_response(session_id, name, operation_id, record));
        }

        if config
            .command
            .as_ref()
            .is_some_and(|command| !command.trim().is_empty())
            && !self.stdio_available.load(Ordering::Acquire)
        {
            return Err(McpControlError::unsupported());
        }

        let existed = self.configs.read().contains_key(&name);
        if existed {
            if !self.is_visible_to_session(&name, &session_id) {
                return Err(McpControlError::new(
                    -32001,
                    "server_not_found",
                    "MCP server was not found",
                ));
            }
            if !self.control_descriptor(&name).restart {
                return Err(McpControlError::unsupported());
            }
        } else {
            let normalized =
                super::super::tool_bridge::sanitize_name_component(&name).to_ascii_lowercase();
            if self
                .configs
                .read()
                .keys()
                .chain(self.clients.read().keys())
                .any(|existing| {
                    super::super::tool_bridge::sanitize_name_component(existing)
                        .to_ascii_lowercase()
                        == normalized
                })
            {
                return Err(McpControlError::new(
                    -32000,
                    "name_conflict",
                    "MCP server name is already registered",
                ));
            }
        }

        // Preserve live runtime provenance when the wire snapshot omitted it.
        if config.source.is_none() {
            config.source = self
                .configs
                .read()
                .get(&name)
                .and_then(|live| live.source.clone())
                .or(Some(ConfigSource::Global(std::path::PathBuf::from(
                    "reconcile",
                ))));
        }

        self.cancel_owned_background(&name).await;
        let _operation = slot.operation.clone().try_lock_owned().map_err(|_| {
            McpControlError::new(-32000, "server_busy", "MCP server operation is in progress")
        })?;

        // Replace always revokes/drains first so old callbacks cannot dual-start.
        if existed {
            self.close_server_connection(&name, true).await?;
        }

        {
            let _admission = self.lifecycle_registration.lock();
            if !self.is_open() {
                return Err(McpControlError::new(
                    -32000,
                    "pool_closed",
                    "MCP pool is closing",
                ));
            }
            self.configs.write().insert(name.clone(), config.clone());
            slot.note_config_revision();
            slot.transient.store(false, Ordering::Release);
            slot.stopped.store(false, Ordering::Release);
        }

        let outcome_kind = if existed {
            McpReconcileOutcomeKind::Replaced
        } else {
            McpReconcileOutcomeKind::Installed
        };
        let effective_source = config.source.as_ref().map(source_label);

        if config.disabled == Some(true) {
            self.set_disabled(&name).await;
            self.bump_catalog_generation();
            self.withdraw_discovery();
            let generation = self.catalog_generation.load(Ordering::Acquire);
            let record = AppliedReconcile {
                operation_id: operation_id.clone(),
                target_fingerprint: fingerprint,
                outcome: McpReconcileOutcomeKind::Disabled,
                status: McpControlStatus::Idle,
                generation,
                effective_source,
                detail: None,
                terminal_success: true,
            };
            self.store_reconcile(&name, record.clone());
            return Ok(reconcile_response(session_id, name, operation_id, record));
        }

        // Share Doctor / initialize admission: missing required deps → Skipped (not disabled).
        if let Some(reason) =
            crate::mcp::doctor::ordinary_skip_reason(&config, &crate::mcp::doctor::ProcessEnv)
        {
            // Publish diagnosis while the slot is still open to registration, then
            // stop reconnect admission so Skipped cannot spin (§8 / §9.2).
            McpClientPool::insert_skipped(&self, &name, reason.clone());
            slot.stopped.store(true, Ordering::Release);
            self.bump_catalog_generation();
            self.withdraw_discovery();
            let generation = self.catalog_generation.load(Ordering::Acquire);
            let record = AppliedReconcile {
                operation_id: operation_id.clone(),
                target_fingerprint: fingerprint,
                outcome: McpReconcileOutcomeKind::MissingDependencies,
                status: McpControlStatus::Idle,
                generation,
                effective_source,
                detail: Some(reason),
                terminal_success: false,
            };
            self.store_reconcile(&name, record.clone());
            return Ok(reconcile_response(session_id, name, operation_id, record));
        }

        if config.dynamic {
            self.clients.write().remove(&name);
            self.bump_catalog_generation();
            self.withdraw_discovery();
            let generation = self.catalog_generation.load(Ordering::Acquire);
            let record = AppliedReconcile {
                operation_id: operation_id.clone(),
                target_fingerprint: fingerprint,
                outcome: McpReconcileOutcomeKind::DeferredDynamic,
                status: McpControlStatus::Idle,
                generation,
                effective_source,
                detail: None,
                terminal_success: true,
            };
            self.store_reconcile(&name, record.clone());
            return Ok(reconcile_response(session_id, name, operation_id, record));
        }

        let result = self.reconnect_managed(&name, None, false).await;
        let (status, detail, terminal_success) = match self.client(&name) {
            Some(h) if h.oauth_status == OAuthStatus::NeedsAuthorization => {
                (McpControlStatus::NeedsAuthorization, None, true)
            }
            Some(h) if h.status == ClientStatus::Connected && result.is_ok() => {
                (McpControlStatus::Connected, None, true)
            }
            _ => {
                let error = result
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "MCP connection did not become ready".into());
                tracing::error!(server=%name, %error, "MCP reconcile connect failed");
                if self.is_open() && self.client(&name).is_none() {
                    McpClientPool::insert_failed(&self, &name, error.clone());
                }
                return Err(McpControlError::new(-32603, "connection_failed", error));
            }
        };
        self.withdraw_discovery();
        let generation = self.catalog_generation.load(Ordering::Acquire);
        let record = AppliedReconcile {
            operation_id: operation_id.clone(),
            target_fingerprint: fingerprint,
            outcome: outcome_kind,
            status,
            generation,
            effective_source,
            detail,
            terminal_success,
        };
        self.store_reconcile(&name, record.clone());
        Ok(reconcile_response(session_id, name, operation_id, record))
    }

    async fn reconcile_remove(
        self: Arc<Self>,
        slot: Arc<ServerSlot>,
        session_id: String,
        name: String,
        operation_id: String,
        fingerprint: u64,
    ) -> Result<McpControlResponse, McpControlError> {
        let existed = self.configs.read().contains_key(&name);
        if existed {
            if !self.is_visible_to_session(&name, &session_id) {
                return Err(McpControlError::new(
                    -32001,
                    "server_not_found",
                    "MCP server was not found",
                ));
            }
            if !self.control_descriptor(&name).restart {
                return Err(McpControlError::unsupported());
            }
        }

        self.cancel_owned_background(&name).await;
        let _operation = slot.operation.clone().try_lock_owned().map_err(|_| {
            McpControlError::new(-32000, "server_busy", "MCP server operation is in progress")
        })?;

        if existed {
            // Revoke + drain before entry removal (same lifecycle as stop, then uninstall).
            self.close_server_connection(&name, true).await?;
        }
        self.remove_server(&name).await;
        self.invalidate_tools_cache(&name).await;
        self.control.applied_reconcile.lock().remove(&name);
        self.withdraw_discovery();

        let generation = self.catalog_generation.load(Ordering::Acquire);
        let record = AppliedReconcile {
            operation_id: operation_id.clone(),
            target_fingerprint: fingerprint,
            outcome: McpReconcileOutcomeKind::Removed,
            status: McpControlStatus::Stopped,
            generation,
            effective_source: None,
            detail: None,
            terminal_success: true,
        };
        // Keep idempotency for retries of the same uninstall op even after entry removal.
        self.store_reconcile(&name, record.clone());
        Ok(reconcile_response(session_id, name, operation_id, record))
    }

    async fn cancel_owned_background(&self, name: &str) {
        if let Some(flow) = self.active_oauth_flow(name) {
            self.revoke_oauth_connection(&McpConnectionKey::static_server(name));
            self.stop_background(&McpTaskKey::OAuth(flow)).await;
            self.revoke_oauth_connection(&McpConnectionKey::static_server(name));
        }
        self.stop_background(&McpTaskKey::Reconnect(name.to_owned()))
            .await;
    }

    fn previous_reconcile(
        &self,
        name: &str,
        operation_id: &str,
        fingerprint: u64,
    ) -> Result<Option<AppliedReconcile>, McpControlError> {
        let guard = self.control.applied_reconcile.lock();
        let Some(previous) = guard.get(name) else {
            return Ok(None);
        };
        if previous.operation_id != operation_id {
            return Ok(None);
        }
        if previous.target_fingerprint != fingerprint {
            return Err(McpControlError::invalid(
                "reconcile retry target does not match the committed operation",
            ));
        }
        Ok(Some(previous.clone()))
    }

    fn store_reconcile(&self, name: &str, record: AppliedReconcile) {
        self.control
            .applied_reconcile
            .lock()
            .insert(name.to_owned(), record);
    }
}

fn reconcile_response(
    session_id: String,
    server_name: String,
    operation_id: String,
    record: AppliedReconcile,
) -> McpControlResponse {
    McpControlResponse {
        session_id,
        server_name,
        action: McpControlAction::Reconcile,
        status: record.status,
        operation_id: Some(operation_id),
        apply: Some(McpReconcileApplyResult {
            outcome: record.outcome,
            generation: record.generation,
            effective_source: record.effective_source,
            retryable: Some(!record.terminal_success),
            detail: record.detail,
        }),
    }
}

fn already_applied_response(
    session_id: String,
    server_name: String,
    operation_id: String,
    previous: AppliedReconcile,
) -> McpControlResponse {
    McpControlResponse {
        session_id,
        server_name,
        action: McpControlAction::Reconcile,
        status: previous.status,
        operation_id: Some(operation_id),
        apply: Some(McpReconcileApplyResult {
            outcome: McpReconcileOutcomeKind::AlreadyApplied,
            generation: previous.generation,
            effective_source: previous.effective_source,
            retryable: Some(false),
            detail: previous.detail,
        }),
    }
}

fn target_fingerprint(target: &McpReconcileTarget) -> u64 {
    let mut hasher = DefaultHasher::new();
    match target {
        McpReconcileTarget::Remove => {
            "remove".hash(&mut hasher);
        }
        McpReconcileTarget::Upsert {
            config,
            project_shadowed,
        } => {
            "upsert".hash(&mut hasher);
            project_shadowed.hash(&mut hasher);
            // Stable wire snapshot: source/workspace are runtime-only and skipped.
            if let Ok(value) = serde_json::to_value(config) {
                value.to_string().hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

fn source_label(source: &ConfigSource) -> String {
    match source {
        ConfigSource::Project(_) => "project".into(),
        ConfigSource::Global(_) => "global".into(),
        ConfigSource::Plugin => "plugin".into(),
        ConfigSource::Builtin { .. } => "builtin".into(),
        ConfigSource::WorkspaceRemote => "workspace_remote".into(),
        ConfigSource::Acp => "acp".into(),
    }
}
