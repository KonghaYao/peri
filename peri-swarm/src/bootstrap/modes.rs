//! Mode-specific service assembly for the two supported launch modes.
//!
//! The shared runner in [`super::launch`] owns the common process order. A mode
//! supplies three things: the public [`SwarmService`] the gateway and scheduler
//! use, the server tasks that mode starts (the Rivet registry for Cluster), and
//! an optional stop port for hosts the mode keeps in-process (Mini's ACP hosts).
//! Concrete ACP/Rivet types stay in this module, never in the runner.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::task::JoinHandle;

use super::stores::Stores;
use super::{BootstrapConfig, BootstrapError};
#[cfg(feature = "full")]
use crate::actor::deployment::{current_deployment, install_deployment, StaticDeployment};
use crate::actor::runtime::ChildShutdown;
use crate::actor::vault_mount::VaultRuntimeConfig;
use crate::actor::AcpSwarmService;
#[cfg(feature = "full")]
use crate::gateway::{RivetServiceConfig, RivetSwarmService};
use crate::service::SwarmService;
use crate::store::SwarmStore;
#[cfg(feature = "full")]
use rivetkit::client::{Client, ClientConfig};
#[cfg(feature = "full")]
use rivetkit::ServeConfig;
#[cfg(feature = "full")]
use tokio_util::sync::CancellationToken;

/// One server task a mode contributed, with the exit channel the runner maps.
pub(super) struct NamedTask {
    pub(super) component: &'static str,
    pub(super) failure: fn(String) -> BootstrapError,
    pub(super) handle: JoinHandle<Result<(), String>>,
}

impl NamedTask {
    pub(super) fn new(
        component: &'static str,
        failure: fn(String) -> BootstrapError,
        handle: JoinHandle<Result<(), String>>,
    ) -> Self {
        Self {
            component,
            failure,
            handle,
        }
    }
}

/// The result channel of a server task, kept as one alias for the runner and
/// its tests.
pub(super) type TaskResult = Result<Result<(), String>, tokio::task::JoinError>;

/// Stop every live session host this mode keeps inside the process.
#[async_trait]
pub(super) trait SessionHostStop: Send + Sync {
    async fn stop_all(&self) -> Vec<ChildShutdown>;
}

/// Everything a mode contributes to the shared process runner.
pub(super) struct Assembly {
    pub(super) service: Arc<dyn SwarmService>,
    pub(super) tasks: Vec<NamedTask>,
    pub(super) host_stop: Option<Arc<dyn SessionHostStop>>,
}

/// Mini keeps the ACP hosts in this process, so the runner must stop them
/// before the stores close.
pub(super) fn assemble_mini(
    config: &BootstrapConfig,
    stores: &Stores,
    vault_runtime: VaultRuntimeConfig,
) -> Assembly {
    let store: Arc<dyn SwarmStore> = stores.state.clone();
    let local = Arc::new(AcpSwarmService::new_with_session_resources(
        store,
        config.actor_config(vault_runtime),
        Some(Arc::clone(&stores.resources)),
    ));
    let host_stop: Arc<dyn SessionHostStop> = Arc::new(MiniSessionHostStop(Arc::clone(&local)));
    let service: Arc<dyn SwarmService> = local;
    Assembly {
        service,
        tasks: Vec::new(),
        host_stop: Some(host_stop),
    }
}

struct MiniSessionHostStop(Arc<AcpSwarmService>);

#[async_trait]
impl SessionHostStop for MiniSessionHostStop {
    async fn stop_all(&self) -> Vec<ChildShutdown> {
        self.0.shutdown_all().await
    }
}

/// Cluster hands session ownership to Rivet: the process installs the actor
/// deployment and serves the registry on the shared shutdown token.
#[cfg(feature = "full")]
pub(super) fn assemble_cluster(
    config: &BootstrapConfig,
    stores: &Stores,
    vault_runtime: VaultRuntimeConfig,
    rivet_token: String,
    shutdown: CancellationToken,
) -> Assembly {
    let store: Arc<dyn SwarmStore> = stores.state.clone();
    if current_deployment().is_some() {
        tracing::debug!("a swarm deployment was already installed; the first install wins");
    }
    let deployment = install_deployment(StaticDeployment::new_with_session_resources(
        Arc::clone(&store),
        config.actor_config(vault_runtime),
        Some(Arc::clone(&stores.resources)),
    ));
    let store = deployment.store();

    let endpoint = config.rivet.endpoint_string();
    let client = Client::new(
        ClientConfig::new(endpoint.clone())
            .token(rivet_token.clone())
            .namespace(config.rivet.namespace.clone())
            .pool_name(config.rivet.pool.clone()),
    );
    let service: Arc<dyn SwarmService> = Arc::new(RivetSwarmService::new(
        client,
        Arc::clone(&store),
        RivetServiceConfig {
            // The standalone environments surface is not actor-owned; the
            // gateway needs the same bridge the actors use.
            sandbox: config
                .sandbox
                .clone()
                .map(crate::sandbox::SandboxClient::new),
            ..RivetServiceConfig::default()
        },
    ));

    let registry_task = {
        let registry = crate::actor::swarm::registry();
        let serve_config = ServeConfig {
            endpoint,
            token: Some(rivet_token),
            namespace: config.rivet.namespace.clone(),
            pool_name: config.rivet.pool.clone(),
            engine_spawn: config.rivet.engine_spawn.rivetkit_mode(),
            ..ServeConfig::default()
        };
        tokio::spawn(async move {
            registry
                .serve_with_config(serve_config, shutdown)
                .await
                .map_err(|error| error.to_string())
        })
    };

    Assembly {
        service,
        tasks: vec![NamedTask::new(
            "rivet registry",
            BootstrapError::Registry,
            registry_task,
        )],
        host_stop: None,
    }
}
