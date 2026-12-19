//! Deployment configuration and session-store resolution for the ACP host.

use super::*;
use crate::actor::DeploymentCapabilityProfile;
use crate::artifacts::{ArtifactMcpKey, ArtifactService};

/// Configuration of the in-process runtime.
#[derive(Clone)]
pub struct ActorServiceConfig {
    /// Immutable deployment policy shared by creation and reattachment.
    pub capability_profile: DeploymentCapabilityProfile,
    /// Trusted settings document (tests / SDK). `None` loads the layered
    /// configuration from `cwd`; either way credentials come from the
    /// deployment configuration, never from a request.
    pub settings_json: Option<String>,
    /// Local Peri session store used by the host. `None` uses the deployment
    /// default (`~/.peri/threads/threads.db`). Ignored when
    /// [`Self::session_store`] is set.
    pub session_store_path: Option<PathBuf>,
    /// Remote Peri session store for the child hosts (S6b). When set, a child
    /// opens this deployment remotely (`design §4.1`); it never falls back to
    /// the local SQLite file.
    pub session_store: Option<SessionStoreDeployment>,
    /// Stable machine UUID required by the remote/virtual-workspace open.
    pub machine_id: Option<Uuid>,
    /// Absolute, normalized virtual workspace root for the remote open.
    pub workspace_root: Option<PathBuf>,
    /// Deployment default model. A request that names a different model is
    /// rejected: one model per actor (`design §0.4-3`).
    pub model: Option<String>,
    pub channel_capacity: usize,
    /// Rust sandbox service (S8a3a). `None` makes `openai_hosted` fail with a
    /// diagnosable error; `none` sessions never touch it.
    pub sandbox: Option<SandboxClient>,
    /// 只经受信 bridge 装配专用会话；不使用普通 sandbox transport。
    pub vaults: VaultRuntimeConfig,
    /// Session artifact service shared with the gateway. ACP hosts receive the
    /// internal `swarm_artifacts` MCP server only when this is set together
    /// with [`Self::internal_base_url`].
    pub artifacts: Option<Arc<ArtifactService>>,
    /// Reachable loopback base URL (`http://127.0.0.1:<bound-port>`) of the
    /// gateway that serves `/v1/internal/artifacts/mcp`.
    pub internal_base_url: Option<String>,
    /// Signing key for per-session artifact MCP tokens, derived from the
    /// deployment API key. `Debug` never renders it.
    pub artifact_mcp_key: Option<ArtifactMcpKey>,
}

impl std::fmt::Debug for ActorServiceConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActorServiceConfig")
            .field("capability_profile", &self.capability_profile)
            .field(
                "settings_json",
                &self.settings_json.as_ref().map(|_| "<redacted>"),
            )
            .field("session_store_configured", &self.session_store.is_some())
            .field("model_configured", &self.model.is_some())
            .field("channel_capacity", &self.channel_capacity)
            .field("sandbox", &self.sandbox.as_ref().map(|_| "<redacted>"))
            .field("artifacts_configured", &self.artifacts.is_some())
            .field(
                "internal_base_url_configured",
                &self.internal_base_url.is_some(),
            )
            .field(
                "artifact_mcp_key",
                &self.artifact_mcp_key.as_ref().map(|_| "<redacted>"),
            )
            .finish_non_exhaustive()
    }
}

impl ActorServiceConfig {
    /// Explicitly request the restricted deployment without any optional sources.
    pub fn cluster_closed() -> Self {
        Self::new(DeploymentCapabilityProfile::ClusterClosed)
    }

    pub fn new(capability_profile: DeploymentCapabilityProfile) -> Self {
        Self {
            capability_profile,
            settings_json: None,
            session_store_path: None,
            session_store: None,
            machine_id: None,
            workspace_root: None,
            model: None,
            channel_capacity: 256,
            sandbox: None,
            vaults: VaultRuntimeConfig::default(),
            artifacts: None,
            internal_base_url: None,
            artifact_mcp_key: None,
        }
    }
}

/// One resolution of the deployment's session store, shared by host assembly
/// and the read-only subagent reader. A remote deployment never falls back to
/// the local SQLite file here; the open path decides that.
pub(super) fn configured_session_store(config: &ActorServiceConfig) -> SessionStoreDeployment {
    config
        .session_store
        .clone()
        .unwrap_or_else(|| local_session_store(config.session_store_path.clone()))
}

/// Build the lazy read-only reader shared by every executor of one factory.
pub(super) fn subagent_reader_for(config: &ActorServiceConfig) -> SubagentReader {
    SubagentReader::new(
        configured_session_store(config),
        config.machine_id,
        config.workspace_root.clone(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_debug_never_contains_credentials_or_workspace_paths() {
        let cfg = ActorServiceConfig {
            settings_json: Some("credential-marker".to_owned()),
            session_store_path: Some(PathBuf::from("/workspace/secret-marker")),
            ..ActorServiceConfig::cluster_closed()
        };
        assert!(!format!("{cfg:?}").contains("marker"));
    }
}
