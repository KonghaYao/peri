//! Mode-specific service assembly for the two supported launch modes.
//!
//! The shared runner in [`super::launch`] owns the common process order. A mode
//! supplies the public [`SwarmService`] the gateway and scheduler use, the
//! server tasks that mode starts (the Rivet registry for Cluster), an optional
//! startup step that must finish before the router serves, and an optional stop
//! port for hosts the mode keeps in-process (Mini's ACP hosts). Concrete
//! ACP/Rivet types stay in this module, never in the runner.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::stores::Stores;
use super::supervise::{NamedTask, TaskRole};
use super::BootstrapConfig;
#[cfg(feature = "rivet")]
use super::BootstrapError;
#[cfg(feature = "rivet")]
use crate::actor::deployment::{current_deployment, install_deployment, StaticDeployment};
use crate::actor::runtime::ChildShutdown;
use crate::actor::service::{LocalOptions, LocalSessionDirectory, SessionFactory};
use crate::actor::vault_mount::VaultRuntimeConfig;
use crate::actor::VaultHostStops;
#[cfg(feature = "rivet")]
use crate::gateway::{RivetServiceConfig, RivetSwarmService};
use crate::service::{ProductionSwarmService, SwarmService};
use crate::store::SwarmStore;
#[cfg(feature = "rivet")]
use rivetkit::client::{Client, ClientConfig};
#[cfg(feature = "rivet")]
use rivetkit::ServeConfig;
use tokio_util::sync::CancellationToken;

/// Bound for in-flight turns to write their own terminal before the close path
/// settles them. Only this wait is bounded by the grace: each settlement write
/// runs under the store budget, so a stalled state store can keep shutdown open
/// well past it (and the settlement may still fail). Whatever remains is
/// settled by the next startup scan.
const SHUTDOWN_SETTLE_GRACE: Duration = Duration::from_secs(2);

/// Stop every live session host this mode keeps inside the process.
#[async_trait]
pub(super) trait SessionHostStop: Send + Sync {
    async fn stop_all(&self) -> Vec<ChildShutdown>;
}

/// Work a mode must finish after its service is assembled and before the
/// router serves the first request.
#[async_trait]
pub(super) trait SessionHostStartup: Send + Sync {
    /// Settle the sessions a previous host of this deployment left open.
    ///
    /// An error must stop the process: serving would report `in_progress` for
    /// a session no host can execute.
    async fn settle_previous_host(&self) -> Result<(), String>;
}

/// Everything a mode contributes to the shared process runner.
pub(super) struct Assembly {
    pub(super) service: Arc<dyn SwarmService>,
    pub(super) tasks: Vec<NamedTask>,
    pub(super) startup: Option<Arc<dyn SessionHostStartup>>,
    pub(super) host_stop: Option<Arc<dyn SessionHostStop>>,
}

/// Mini keeps the ACP hosts in this process, so the runner must settle the
/// previous host's turns before serving and stop them before the stores close.
pub(super) fn assemble_mini(
    config: &BootstrapConfig,
    stores: &Stores,
    vault_runtime: VaultRuntimeConfig,
    shutdown: CancellationToken,
) -> Assembly {
    let store: Arc<dyn SwarmStore> = stores.state.clone();
    let actor_config = config.actor_config(vault_runtime);
    // The shared service owns list/metrics/environments; session commands go
    // through the keyed directory, one single-key executor per logicalId. The
    // process owns the Vault stop ledger and the stop token, so every executor
    // borrows the same resources instead of minting its own.
    let sandbox = actor_config.sandbox.clone();
    let factory = SessionFactory::shared_process(
        Arc::clone(&store),
        actor_config,
        Some(Arc::clone(&stores.resources)),
        Arc::new(VaultHostStops::default()),
        CancellationToken::new(),
    );
    // Idle retirement is Mini-only: Cluster keeps Rivet's actor sleep. `0`
    // disables it, so a deployment that wants hosts to live until delete or
    // process exit keeps the previous behavior.
    let options = LocalOptions {
        idle_after: config.session_idle,
        ..LocalOptions::default()
    };
    let directory = LocalSessionDirectory::with_idle(factory, Arc::clone(&store), options);
    let mut tasks = Vec::new();
    if config.session_idle.is_some() {
        let idle_directory = Arc::clone(&directory);
        tasks.push(NamedTask::new(
            "session idle scheduler",
            TaskRole::Optional,
            async move { idle_directory.run_idle_sessions(shutdown).await },
        ));
    }
    let host = Arc::new(MiniSessionHost(Arc::clone(&directory)));
    let startup: Arc<dyn SessionHostStartup> = host.clone();
    let host_stop: Arc<dyn SessionHostStop> = host;
    let service: Arc<dyn SwarmService> = Arc::new(ProductionSwarmService::with_commands(
        store, sandbox, directory,
    ));
    Assembly {
        service,
        tasks,
        startup: Some(startup),
        host_stop: Some(host_stop),
    }
}

struct MiniSessionHost(Arc<LocalSessionDirectory>);

#[async_trait]
impl SessionHostStartup for MiniSessionHost {
    async fn settle_previous_host(&self) -> Result<(), String> {
        // Mini is one process, so every persisted `running` row and open turn
        // belongs to the previous host (#730).
        self.0
            .settle_ownerless_sessions()
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

#[async_trait]
impl SessionHostStop for MiniSessionHost {
    async fn stop_all(&self) -> Vec<ChildShutdown> {
        // A clean SIGTERM must not leave `running + in_progress`: the child
        // close fails the in-flight prompt, and turns still open after the
        // bounded grace are settled as host-exited before the store closes
        // (#730). A stalled store can outlast the grace; the next startup scan
        // covers what was left.
        self.0.shutdown_all_and_settle(SHUTDOWN_SETTLE_GRACE).await
    }
}

/// Cluster hands session ownership to Rivet: the process installs the actor
/// deployment and serves the registry on the shared shutdown token.
#[cfg(feature = "rivet")]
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

    let registry = crate::actor::swarm::registry();
    let serve_config = ServeConfig {
        endpoint,
        token: Some(rivet_token),
        namespace: config.rivet.namespace.clone(),
        pool_name: config.rivet.pool.clone(),
        engine_spawn: config.rivet.engine_spawn.rivetkit_mode(),
        ..ServeConfig::default()
    };
    let registry_task = NamedTask::new(
        "rivet registry",
        TaskRole::Required(BootstrapError::Registry),
        async move {
            registry
                .serve_with_config(serve_config, shutdown)
                .await
                .map_err(|error| error.to_string())
        },
    );

    Assembly {
        service,
        tasks: vec![registry_task],
        startup: None,
        host_stop: None,
    }
}
