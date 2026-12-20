//! Mode-specific service assembly for the two supported launch modes.
//!
//! The shared runner in [`super::launch`] owns the common process order. A mode
//! supplies the public [`SwarmService`] the gateway and scheduler use, the
//! server tasks that mode starts (the Rivet registry for Cluster), a
//! startup check that must finish before the router serves, and an optional stop
//! port for hosts the mode keeps in-process (Mini's ACP hosts). Concrete
//! ACP/Rivet types stay in this module, never in the runner.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::stores::Stores;
use super::supervise::{NamedTask, TaskRole};
use super::{BootstrapConfig, BootstrapError};
#[cfg(feature = "rivet")]
use crate::actor::deployment::{install_deployment, ActorDeployment, StaticDeployment};
use crate::actor::runtime::ChildShutdown;
use crate::actor::service::SessionFactory;
use crate::actor::vault_mount::VaultRuntimeConfig;
use crate::actor::{DeploymentCapabilityProfile, VaultHostStops};
#[cfg(feature = "rivet")]
use crate::dispatch::cluster::{actor, RivetServiceConfig, RivetSwarmService};
use crate::dispatch::local::{LocalOptions, LocalSessionDirectory, LocalStats};
use crate::observability::{
    DirectorySnapshot, LifecycleCounters, LimitsSnapshot, Mode, StatsSource,
};
use crate::service::{ProductionSwarmService, SwarmService, DEFAULT_MAX_SUBSCRIPTIONS};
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
    /// A conflicting close can keep the generation in the directory without
    /// producing a fresh ACP stop report.
    fn remaining_generations(&self) -> usize;
}

/// Executed once under process supervision. Mini settles ownerless turns;
/// Cluster waits for its deployment-scoped directory to become reachable.
pub(super) type StartupCheck = futures::future::BoxFuture<'static, Result<(), BootstrapError>>;

/// Everything a mode contributes to the shared process runner.
pub(super) struct Assembly {
    pub(super) service: Arc<dyn SwarmService>,
    pub(super) tasks: Vec<NamedTask>,
    pub(super) startup: StartupCheck,
    pub(super) host_stop: Option<Arc<dyn SessionHostStop>>,
    pub(super) stats: Arc<dyn StatsSource>,
    pub(super) counters: LifecycleCounters,
    pub(super) limits: LimitsSnapshot,
}

/// Mini's process-wide statistics: the keyed directory plus shared counters.
pub struct MiniStatsSource {
    directory: Arc<LocalSessionDirectory>,
    counters: LifecycleCounters,
}

impl MiniStatsSource {
    #[must_use]
    pub fn new(directory: Arc<LocalSessionDirectory>, counters: LifecycleCounters) -> Self {
        Self {
            directory,
            counters,
        }
    }

    #[must_use]
    pub fn counters(&self) -> LifecycleCounters {
        self.counters.clone()
    }
}

impl StatsSource for MiniStatsSource {
    fn directory(&self) -> Option<DirectorySnapshot> {
        Some(directory_snapshot(self.directory.stats()))
    }

    fn mode(&self) -> Mode {
        Mode::Mini
    }
}

/// Cluster's process statistics: counters only, because Rivet owns placement.
#[cfg(feature = "rivet")]
pub struct ClusterStatsSource {
    counters: LifecycleCounters,
}

#[cfg(feature = "rivet")]
impl ClusterStatsSource {
    #[must_use]
    pub fn new(counters: LifecycleCounters) -> Self {
        Self { counters }
    }

    #[must_use]
    pub fn counters(&self) -> LifecycleCounters {
        self.counters.clone()
    }
}

#[cfg(feature = "rivet")]
impl StatsSource for ClusterStatsSource {
    fn directory(&self) -> Option<DirectorySnapshot> {
        None
    }

    fn mode(&self) -> Mode {
        Mode::Cluster
    }
}

fn count(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn directory_snapshot(stats: LocalStats) -> DirectorySnapshot {
    DirectorySnapshot {
        resident_keys: count(stats.entries),
        retiring: count(stats.retiring),
        stop_unconfirmed: count(stats.stop_unconfirmed),
        generations: stats.generations,
        armed_deadlines: count(stats.armed_deadlines),
        active_commands: count(stats.active_commands),
        waiting_commands: count(stats.waiting_commands),
        admission_active: count(stats.admission_active),
        admission_waiting: count(stats.admission_waiting),
    }
}

fn limits_snapshot(
    config: &BootstrapConfig,
    channel_capacity: usize,
    local: Option<&LocalOptions>,
) -> LimitsSnapshot {
    LimitsSnapshot {
        max_initializing: local.map(|options| count(options.max_initializing)),
        max_init_waiters: local.map(|options| count(options.max_init_waiters)),
        channel_capacity: count(channel_capacity),
        max_subscriptions: count(DEFAULT_MAX_SUBSCRIPTIONS),
        maintenance_trim_secs: super::maintenance::ALLOCATOR_TRIM_INTERVAL.as_secs(),
        stats_interval_secs: config.stats_interval.map(|interval| interval.as_secs()),
    }
}

/// Mini keeps the ACP hosts in this process, so the runner must settle the
/// previous host's turns before serving and stop them before the stores close.
pub(super) fn assemble_mini(
    config: &BootstrapConfig,
    stores: &Stores,
    vault_runtime: VaultRuntimeConfig,
    artifacts: Option<Arc<crate::artifacts::ArtifactService>>,
    internal_base_url: Option<String>,
    shutdown: CancellationToken,
    owner_lost: CancellationToken,
) -> Assembly {
    let store: Arc<dyn SwarmStore> = stores.state.clone();
    let counters = LifecycleCounters::new();
    let mut actor_config =
        config.actor_config(vault_runtime, DeploymentCapabilityProfile::MiniFull);
    actor_config.artifacts = artifacts;
    actor_config.internal_base_url = internal_base_url;
    let channel_capacity = actor_config.channel_capacity;
    // The shared service owns list/metrics/environments; session commands go
    // through the keyed directory, one single-key executor per logicalId. The
    // process owns the Vault stop ledger and the stop token, so every executor
    // borrows the same resources instead of minting its own.
    let sandbox = actor_config.sandbox.clone();
    let factory = SessionFactory::shared_process_counted(
        Arc::clone(&store),
        actor_config,
        Some(Arc::clone(&stores.resources)),
        Arc::new(VaultHostStops::default()),
        // A failed lock monitor must reach active prompts even when an
        // unrelated gateway task is still draining. A graceful SIGTERM keeps
        // ownership during that drain so receipts and terminals can finish.
        owner_lost,
        counters.clone(),
    );
    // Idle retirement is Mini-only: Cluster keeps Rivet's actor sleep. `0`
    // disables it, so a deployment that wants hosts to live until delete or
    // process exit keeps the previous behavior.
    let options = LocalOptions {
        idle_after: config.session_idle,
        ..LocalOptions::default()
    };
    let limits = limits_snapshot(config, channel_capacity, Some(&options));
    let directory = LocalSessionDirectory::with_idle(factory, Arc::clone(&store), options);
    let mut tasks = Vec::new();
    if config.session_idle.is_some() {
        let idle_directory = Arc::clone(&directory);
        tasks.push(NamedTask::new(
            "session idle scheduler",
            TaskRole::Required(BootstrapError::SessionIdle),
            async move { idle_directory.run_idle_sessions(shutdown).await },
        ));
    }
    let startup_directory = Arc::clone(&directory);
    let startup = Box::pin(async move {
        startup_directory
            .settle_ownerless_sessions()
            .await
            .map(|_| ())
            .map_err(|error| BootstrapError::StaleTurnSettlement(error.to_string()))
    });
    let host_stop = Arc::new(MiniSessionHost(Arc::clone(&directory)));
    let stats = Arc::new(MiniStatsSource::new(
        Arc::clone(&directory),
        counters.clone(),
    ));
    let service: Arc<dyn SwarmService> = Arc::new(ProductionSwarmService::with_commands(
        store, sandbox, directory,
    ));
    Assembly {
        service,
        tasks,
        startup,
        host_stop: Some(host_stop),
        stats,
        counters,
        limits,
    }
}

struct MiniSessionHost(Arc<LocalSessionDirectory>);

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

    fn remaining_generations(&self) -> usize {
        self.0.stats().entries
    }
}

/// Cluster hands session ownership to Rivet: the process installs the actor
/// deployment and serves the registry on the shared shutdown token.
#[cfg(feature = "rivet")]
pub(super) fn assemble_cluster(
    config: &BootstrapConfig,
    stores: &Stores,
    vault_runtime: VaultRuntimeConfig,
    artifacts: Option<Arc<crate::artifacts::ArtifactService>>,
    internal_base_url: Option<String>,
    rivet_token: String,
    shutdown: CancellationToken,
) -> Result<Assembly, BootstrapError> {
    let store: Arc<dyn SwarmStore> = stores.state.clone();
    let mut actor_config =
        config.actor_config(vault_runtime, DeploymentCapabilityProfile::ClusterClosed);
    actor_config.artifacts = artifacts;
    actor_config.internal_base_url = internal_base_url;
    let sandbox = actor_config.sandbox.clone();
    let channel_capacity = actor_config.channel_capacity;
    let deployment: Arc<dyn ActorDeployment> = StaticDeployment::new_with_session_resources(
        Arc::clone(&store),
        actor_config,
        Some(Arc::clone(&stores.resources)),
    );
    // Check the actual install winner, not a separate preflight read. Sharing a
    // previous process deployment would route actors and HTTP into different
    // state pools, even after the previous pools have already been closed.
    if !Arc::ptr_eq(&deployment, &install_deployment(Arc::clone(&deployment))) {
        return Err(BootstrapError::Registry(
            "a different Rivet deployment is already installed in this process".to_owned(),
        ));
    }
    let counters = deployment.lifecycle_counters();

    let endpoint = config.rivet.endpoint_string();
    let client = Client::new(
        ClientConfig::new(endpoint.clone())
            .token(rivet_token.clone())
            .namespace(config.rivet.namespace.clone())
            .pool_name(config.rivet.pool.clone()),
    );
    let startup = Box::pin(super::engine::confirm_directory(
        client.clone(),
        config.rivet.engine_spawn,
    ));
    let service: Arc<dyn SwarmService> = Arc::new(RivetSwarmService::new(
        client,
        Arc::clone(&store),
        RivetServiceConfig {
            // The standalone environments surface is not actor-owned; the
            // gateway needs the same bridge the actors use.
            sandbox,
            channel_capacity,
        },
    ));

    let registry = actor::registry();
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

    let stats = Arc::new(ClusterStatsSource::new(counters.clone()));
    Ok(Assembly {
        service,
        tasks: vec![registry_task],
        startup,
        host_stop: None,
        stats,
        counters,
        limits: limits_snapshot(config, channel_capacity, None),
    })
}
