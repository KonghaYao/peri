//! Swarm 的进程内宿主准入：普通会话与专用 Vault 会话共用一条装配链。

#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::RwLock;
use peri_acp::host::assemble::{
    assemble_server_config_with_capabilities, HostAssemblyInput, VaultWorkspaceConnector,
};
use peri_acp::host::{spawn_acp_server, AcpHostHandle, AcpServerConfig};
use peri_acp::provider::transport_route::ModelTransportRoute;
use peri_acp::provider::LlmProvider;
use peri_acp::transport::mpsc::{mpsc_transport_pair, MpscClientTransport};
use peri_acp::transport::types::AcpError;
use peri_acp::transport::AcpTransport;
use peri_acp_types::permission::{PermissionMode, SharedPermissionMode};
use peri_acp_types::recovery::RecoveryView;
use peri_acp_types::session_resources::{SessionResourceErrorKind, SessionStoreShutdownPort};
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch, Mutex as AsyncMutex};

use super::recovery_result::{classify_recovery, RecoveryVerdict};
use super::session_open::resolve_session_resources;
use super::spawn_guard::SpawnGuard;
use super::{
    build_config_source, check_recovery_result, read_loop, session_new_params,
    session_resume_params, AcpChild, ChildConfig, ChildError, DeploymentCapabilityProfile, ItemLog,
    SessionEntry,
};
use crate::actor::vault_mount::VaultHostHandoff;
#[cfg(unix)]
use crate::actor::vault_mount::{VaultHostEntry, VaultRun};
use crate::domain::escalation_servers;

/// Start Mini's in-process host for a native ACP client. Its workspace,
/// permissions and session store (including the close right) come from the
/// caller. Only the managed gateway may reserve root session identities.
///
/// The client owns the sole reader. Keep it alive across viewer detachments.
/// Close the transport and await [`AcpHostHandle::shutdown`] on host exit.
pub async fn spawn_interactive_mini(
    mut input: HostAssemblyInput,
    model_transport_route: Option<ModelTransportRoute>,
) -> Result<(MpscClientTransport, AcpHostHandle), AcpError> {
    input.reserved_root_session_id = false;
    input.lazy_workspace = false;
    let mut config = assemble_host(input, DeploymentCapabilityProfile::MiniFull).await?;
    config.model_transport_route = model_transport_route;
    Ok(spawn_host(config, None))
}

async fn assemble_host(
    mut input: HostAssemblyInput,
    profile: DeploymentCapabilityProfile,
) -> Result<AcpServerConfig, AcpError> {
    input.drive_cron_tick &= profile.drive_cron_tick();
    assemble_server_config_with_capabilities(input, profile.host_capabilities()).await
}

fn spawn_host(
    config: AcpServerConfig,
    handoff: Option<&VaultHostHandoff>,
) -> (MpscClientTransport, AcpHostHandle) {
    let (client, server) = mpsc_transport_pair();
    if let Some(handoff) = handoff {
        handoff.mark_opening();
    }
    (client, spawn_acp_server(Arc::new(server), config))
}

/// 专用宿主（Vault）在 ACP 层明确跳过旧 run 的自动续跑。等待中的 Turn 没有可
/// 等待的 continuation，必须按恢复阻断分类并由标准失败结算关闭，不能留在内存
/// 里假装仍有宿主归属。
pub(super) fn classify_attach_recovery(
    dedicated: bool,
    recovery: Option<&RecoveryView>,
    session_id: &str,
    has_open_turn: bool,
) -> RecoveryVerdict {
    if dedicated && has_open_turn {
        RecoveryVerdict::Failed {
            reason: "execution_blocked:unsupported".to_owned(),
            blocked: true,
        }
    } else {
        classify_recovery(recovery, session_id)
    }
}

impl AcpChild {
    /// Only the Peri session store can distinguish a dead synchronous prompt
    /// from durable EnsureProcessing work. Settle it before closing the Swarm
    /// turn, so a crash between databases can safely repeat the operation.
    pub(crate) async fn settle_lost_root(
        resources: &dyn peri_acp_types::session_resources::SessionResources,
        root_id: &peri_acp_types::thread::ThreadId,
    ) -> Result<(), ChildError> {
        resources
            .settle_work_state_after_turn(root_id)
            .await
            .map(|_| ())
            .map_err(|error| ChildError::Local(format!("settle interrupted root: {error}")))
    }

    #[cfg(unix)]
    pub(crate) async fn open_vault(
        config: ChildConfig,
        log: Arc<ItemLog>,
        entry: VaultHostEntry,
        run: &VaultRun,
        socket: PathBuf,
        authorization: &[u8],
        handoff: &VaultHostHandoff,
    ) -> Result<Self, ChildError> {
        let identity = &run.permit.identity;
        if config.root_session_id != identity.root_session_id
            || config.workspace.is_some()
            || !config.mcp_tools.is_empty()
        {
            return Err(vault_workspace_unavailable());
        }
        let workspace = VaultWorkspaceConnector::new(
            socket,
            authorization,
            &identity.sandbox_id,
            run.permit.mount.generation,
            &run.run_id,
            identity.workspace_path.clone(),
        )
        .map_err(|_| vault_workspace_unavailable())?;
        let entry = match entry {
            VaultHostEntry::New => SessionEntry::New,
            VaultHostEntry::Load => SessionEntry::Resume,
            VaultHostEntry::RecoverCreating => SessionEntry::RecoverCreating,
        };
        Self::build(config, log, entry, Some((workspace, handoff))).await
    }

    pub(super) async fn build(
        config: ChildConfig,
        log: Arc<ItemLog>,
        entry: SessionEntry,
        vault: Option<(VaultWorkspaceConnector, &VaultHostHandoff)>,
    ) -> Result<Self, ChildError> {
        let cwd = config.cwd.to_string_lossy().into_owned();
        let source = build_config_source(&config)?;
        let peri_config = source.loaded_merged();
        let provider = match LlmProvider::try_from_source(&source) {
            Ok(Some(provider)) => provider,
            Ok(None) => {
                tracing::warn!(
                    cwd = %cwd,
                    "swarm ACP host has no resolvable LLM provider; the deployment names none"
                );
                return Err(ChildError::ProviderUnavailable(
                    peri_acp::provider::ProviderFailure::unresolved(),
                ));
            }
            Err(failure) => {
                tracing::warn!(
                    cwd = %cwd,
                    reason = failure.reason(),
                    details = %failure.details(),
                    "swarm ACP host provider resolution failed"
                );
                return Err(ChildError::ProviderUnavailable(failure));
            }
        };
        let provider = match config.model.as_deref() {
            Some(model) if model != provider.model_name() => {
                provider.with_model_name(model.to_owned())
            }
            _ => provider,
        };

        let resolved = resolve_session_resources(&config).await?;
        let session_resources = resolved.resources;
        let session_store_shutdown = resolved.shutdown;
        // Keep one clone before the host takes ownership: the actor needs the
        // same facade to read child-thread metadata (`sessions.subagents`).
        let child_session_resources = Some(Arc::clone(&session_resources));
        if entry == SessionEntry::Interrupted {
            // Ordinary prompts also set working before calling the model. A
            // dead synchronous attempt has no owner to settle it. This store
            // transaction preserves stopped and pending EnsureProcessing MQ
            // work, including a result which arrives concurrently.
            let settlement = async {
                Self::settle_lost_root(session_resources.as_ref(), &config.root_session_id).await?;
                // `settle_interrupted_turn` also rehydrates the persisted
                // waiting Turn, so the owner is never only in the store.
                log.settle_interrupted_turn().await.map_err(|error| {
                    ChildError::Local(format!("persist interrupted turn: {error}"))
                })
            }
            .await;
            if let Err(error) = settlement {
                if let Some(shutdown) = session_store_shutdown.as_ref() {
                    if let Err(close_error) = shutdown.shutdown().await {
                        tracing::warn!(%close_error, "failed closing interrupted session resources");
                    }
                }
                return Err(error);
            }
        }

        // The session-wide mode stays `Bypass`; only the declared MCP bindings
        // are scoped into the approval channel. An empty set is observably the
        // pre-approval behavior.
        let permission_mode = SharedPermissionMode::new(PermissionMode::Bypass);
        permission_mode.set_mcp_approval_servers(escalation_servers(&config.mcp_tools));
        let dedicated = vault.is_some();
        let mut host_config = assemble_host(
            HostAssemblyInput {
                provider,
                peri_config: Arc::new(RwLock::new(peri_config)),
                config_source: source,
                permission_mode,
                session_resources,
                workspace_id: None,
                // An injected shared handle carries no close right.
                session_store_shutdown: session_store_shutdown
                    .map(|shutdown| Box::new(shutdown) as Box<dyn SessionStoreShutdownPort>),
                cwd: cwd.clone(),
                bare: false,
                workspace_remote: false,
                // 普通沙箱服务冷代理可以延迟发现；Vault 必须探测已启动的当前 run。
                lazy_workspace: !dedicated,
                drive_cron_tick: true,
                builtin_assembly_mode: None,
                workspace_input: None,
                workspace_resources: None,
                workflow_input: None,
                builtin_closed: Default::default(),
                skills_face_closed: false,
                plugin_face_closed: false,
                prepared_plugins: None,
                session_mcp_servers: None,
                reserved_root_session_id: true,
            },
            config.capability_profile,
        )
        .await
        .map_err(ChildError::rpc)?;
        let handoff = if let Some((connector, handoff)) = vault {
            host_config
                .bind_vault_workspace(config.root_session_id.clone(), connector)
                .map_err(|_| vault_workspace_unavailable())?;
            Some(handoff)
        } else {
            None
        };

        let sessions = host_config.session_manager.clone();
        let (client, host) = spawn_host(host_config, handoff);
        let client = Arc::new(client);

        let reader_client = Arc::clone(&client);
        let root = config.root_session_id.clone();
        let recovery_log = Arc::clone(&log);
        let (root_done, terminal) = watch::channel(false);
        let (entry_result, recovered_root) = oneshot::channel();
        let reader = tokio::spawn(async move {
            read_loop(reader_client, log, &root, root_done, recovered_root).await;
        });

        let mut guard = SpawnGuard::new(
            Self {
                client,
                host: AsyncMutex::new(Some(host)),
                reader: AsyncMutex::new(Some(reader)),
                recovery_terminal: None,
                retry_recovery: AsyncMutex::new(false),
                shutdown: AsyncMutex::new(None),
                session_id: String::new(),
                cwd: cwd.to_owned(),
                session_resources: child_session_resources,
                tasks: None,
                #[cfg(test)]
                cancel_gates: AsyncMutex::new(std::collections::VecDeque::new()),
            },
            handoff,
        );
        let child = guard.child();
        let setup = child
            .enter(&config, &cwd, entry, dedicated)
            .await
            .and_then(|response| check_recovery_result(&response));
        let mut recovery_error: Option<String> = None;
        match setup {
            Ok(recovery) => {
                child.tasks = sessions
                    .get_session(&child.session_id)
                    .map(|session| Arc::downgrade(&session.task_manager));
                let verdict = classify_attach_recovery(
                    dedicated,
                    recovery.as_ref(),
                    &child.session_id,
                    recovery_log.has_open_turn(),
                );
                match verdict {
                    RecoveryVerdict::Recovered if !dedicated => {
                        child.recovery_terminal = Some(terminal);
                    }
                    RecoveryVerdict::Recovered => {}
                    verdict => {
                        // waiting Turn 必须由恢复结果决定归属，不能留在等待态。
                        let waiting = recovery_log.has_open_turn();
                        if waiting {
                            let reason = verdict.reason().to_owned();
                            if let Err(error) = recovery_log.fail_waiting_recovery(&reason).await {
                                tracing::warn!(
                                    %error,
                                    %reason,
                                    "swarm could not fail the waiting turn after recovery"
                                );
                            }
                        }
                        if verdict.blocked() {
                            recovery_error = Some(verdict.reason().to_owned());
                        } else if recovery.is_some() {
                            tracing::warn!(
                                verdict = ?verdict,
                                "ACP reported session recovery without recoverable root work"
                            );
                        }
                    }
                }
            }
            Err(error) => {
                let reason = match &error {
                    ChildError::Local(message)
                        if message.starts_with("invalid ACP recovery result") =>
                    {
                        "invalid_recovery_result"
                    }
                    _ => "resume_failed",
                };
                if recovery_log.has_open_turn() {
                    if let Err(fail_error) = recovery_log.fail_waiting_recovery(reason).await {
                        tracing::warn!(
                            %fail_error,
                            %reason,
                            "swarm could not fail the waiting turn after attach failure"
                        );
                    }
                }
                let _ = entry_result.send(false);
                if !dedicated {
                    return Err(child.finish(Err(error)).await);
                }
                return Err(error);
            }
        }
        if let Some(reason) = recovery_error {
            let error = ChildError::Local(format!("session recovery failed: {reason}"));
            let _ = entry_result.send(false);
            if !dedicated {
                return Err(child.finish(Err(error)).await);
            }
            return Err(error);
        }
        let _ = entry_result.send(child.recovery_terminal.is_some());
        Ok(guard.publish())
    }

    async fn enter(
        &mut self,
        config: &ChildConfig,
        cwd: &str,
        entry: SessionEntry,
        dedicated: bool,
    ) -> Result<Value, ChildError> {
        self.initialize().await?;
        let root = &config.root_session_id;
        let (response, attached) = if entry == SessionEntry::New {
            (self.create_session(config, cwd).await?, false)
        } else {
            let params = session_resume_params(
                entry,
                cwd,
                root,
                config.workspace.as_ref(),
                config.artifacts_mcp.as_ref(),
                &config.mcp_tools,
            );
            let result = self.client.send_request("session/resume", params).await;
            match result {
                Ok(response) => (response, true),
                Err(_)
                    if entry == SessionEntry::RecoverCreating
                        && self.root_is_absent(root).await =>
                {
                    (self.create_session(config, cwd).await?, false)
                }
                Err(error) => return Err(ChildError::rpc(error)),
            }
        };
        let id = response
            .get("sessionId")
            .and_then(Value::as_str)
            .or_else(|| attached.then_some(root.as_str()))
            .ok_or_else(|| ChildError::Local("session/new returned no sessionId".to_owned()))?;
        if (attached || dedicated) && id != root {
            return Err(ChildError::Local(
                "ACP returned a different root session".to_owned(),
            ));
        }
        self.session_id = id.to_owned();
        if dedicated {
            self.host
                .lock()
                .await
                .as_ref()
                .ok_or_else(vault_workspace_unavailable)?
                .await_vault_workspace(root)
                .await
                .map_err(|_| vault_workspace_unavailable())?;
        }
        Ok(response)
    }

    async fn create_session(&self, config: &ChildConfig, cwd: &str) -> Result<Value, ChildError> {
        let mut meta = json!({ "peri.rootSessionId": config.root_session_id });
        if let Some(instructions) = config.instructions.as_deref() {
            meta["peri.instructions"] = json!(instructions);
        }
        self.client
            .send_request(
                "session/new",
                session_new_params(
                    cwd,
                    meta,
                    config.workspace.as_ref(),
                    config.artifacts_mcp.as_ref(),
                    &config.mcp_tools,
                ),
            )
            .await
            .map_err(ChildError::rpc)
    }

    async fn root_is_absent(&self, root: &peri_acp_types::thread::ThreadId) -> bool {
        let Some(resources) = &self.session_resources else {
            return false;
        };
        matches!(resources.load_session_meta(root).await,
            Err(error) if matches!(error.kind(), SessionResourceErrorKind::NotFound))
    }
}

fn vault_workspace_unavailable() -> ChildError {
    ChildError::Local("dedicated Vault workspace is unavailable".to_owned())
}
