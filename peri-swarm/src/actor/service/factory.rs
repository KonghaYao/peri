//! Scoped assembly of [`AcpSwarmService`] executors (P2 S2).
//!
//! A factory fixes the sharing boundary before any key is served: Cluster
//! builds one per actor so a successor never inherits the previous actor's
//! stop proofs; Mini builds one per process and shares the ledger and stop
//! token across every keyed executor. Executors of one factory share the
//! configuration `Arc` and one lazy [`SubagentReader`], so assembling a key
//! never copies `settings_json` or opens another read-only pool.

use super::super::vault_host::VaultHostStops;
use super::*;
use crate::observability::LifecycleCounters;

/// One activation's resource scope for [`AcpSwarmService`] construction.
pub struct SessionFactory {
    store: Arc<dyn SwarmStore>,
    config: Arc<ActorServiceConfig>,
    session_resources: Option<Arc<dyn SessionResources>>,
    subagent_reader: Arc<SubagentReader>,
    stop: CancellationToken,
    counters: LifecycleCounters,
}

impl SessionFactory {
    /// Cluster scope: a fresh stop ledger per actor activation.
    #[must_use]
    pub fn per_activation(
        store: Arc<dyn SwarmStore>,
        config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
    ) -> Self {
        Self::per_activation_counted(store, config, session_resources, LifecycleCounters::new())
    }

    /// Cluster scope with the deployment's process-wide counters, so actor
    /// instances of one process never split the snapshot.
    #[must_use]
    pub fn per_activation_counted(
        store: Arc<dyn SwarmStore>,
        config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
        counters: LifecycleCounters,
    ) -> Self {
        Self::assemble(
            store,
            config,
            session_resources,
            Arc::default(),
            CancellationToken::new(),
            counters,
        )
    }

    /// Mini scope: callers own one ledger and one process stop token.
    ///
    /// Kept as the plain seam for tests and standalone assemblies; the Mini
    /// directory itself uses [`Self::shared_process_counted`].
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn shared_process(
        store: Arc<dyn SwarmStore>,
        config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
        stops: Arc<VaultHostStops>,
        stop: CancellationToken,
    ) -> Self {
        Self::shared_process_counted(
            store,
            config,
            session_resources,
            stops,
            stop,
            LifecycleCounters::new(),
        )
    }

    /// Mini scope with the process-wide counters shared by every keyed executor.
    #[must_use]
    pub(crate) fn shared_process_counted(
        store: Arc<dyn SwarmStore>,
        config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
        stops: Arc<VaultHostStops>,
        stop: CancellationToken,
        counters: LifecycleCounters,
    ) -> Self {
        Self::assemble(store, config, session_resources, stops, stop, counters)
    }

    fn assemble(
        store: Arc<dyn SwarmStore>,
        mut config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
        stops: Arc<VaultHostStops>,
        stop: CancellationToken,
        counters: LifecycleCounters,
    ) -> Self {
        config.vaults.stops = stops;
        let config = Arc::new(config);
        let subagent_reader = Arc::new(subagent_reader_for(&config));
        Self {
            store,
            config,
            session_resources,
            subagent_reader,
            stop,
            counters,
        }
    }

    pub(crate) fn session_resources(&self) -> Option<&dyn SessionResources> {
        self.session_resources.as_deref()
    }

    /// Stop Vault admission for every executor this factory assembles.
    ///
    /// The directory owns the shared Mini ledger, so retirement belongs here
    /// rather than to any one key's shutdown.
    pub(crate) fn retire_vaults(&self) {
        self.config.vaults.stops.retire();
    }

    /// Build the single-key executor for `key`.
    #[must_use]
    pub fn executor(&self, key: LogicalId) -> AcpSwarmService {
        AcpSwarmService::assemble(
            Arc::clone(&self.store),
            Arc::clone(&self.config),
            self.session_resources.as_ref().map(Arc::clone),
            Arc::clone(&self.subagent_reader),
            self.stop.clone(),
            Some(key),
            None,
            self.counters.clone(),
        )
    }

    /// Build the single-key executor the keyed directory owns through an `Arc`.
    ///
    /// The shared form installs the executor's weak self reference. Host
    /// assembly then runs in one managed task, so a caller that is cancelled
    /// (HTTP drop, actor stop) cannot cancel the assembly other waiters share.
    pub(crate) fn shared_executor(&self, key: LogicalId) -> Arc<AcpSwarmService> {
        self.owned_executor(key, std::convert::identity)
    }

    /// Install adapter hooks before publishing the weak self reference. Both
    /// schedulers use the same single-flight activation and attachment tasks.
    pub(crate) fn owned_executor(
        &self,
        key: LogicalId,
        configure: impl FnOnce(AcpSwarmService) -> AcpSwarmService,
    ) -> Arc<AcpSwarmService> {
        Arc::new_cyclic(|weak| {
            configure(AcpSwarmService::assemble(
                Arc::clone(&self.store),
                Arc::clone(&self.config),
                self.session_resources.as_ref().map(Arc::clone),
                Arc::clone(&self.subagent_reader),
                self.stop.clone(),
                Some(key),
                Some(weak.clone()),
                self.counters.clone(),
            ))
        })
    }
}

impl std::fmt::Debug for SessionFactory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionFactory")
            .field("config", &self.config)
            .field(
                "shared_session_resources",
                &self.session_resources.is_some(),
            )
            .field("stopped", &self.stop.is_cancelled())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "factory_test.rs"]
mod factory_test;
