//! Scoped assembly of [`AcpSwarmService`] executors (P2 S2).
//!
//! A factory fixes the sharing boundary before any key is served: Cluster
//! builds one per actor so a successor never inherits the previous actor's
//! stop proofs; Mini will build one per process and share the ledger and stop
//! token across keyed executors (S3). Executors of one factory share the
//! configuration `Arc` and one lazy [`SubagentReader`], so assembling a key
//! never copies `settings_json` or opens another read-only pool.

use super::super::vault_host::VaultHostStops;
use super::*;

/// One activation's resource scope for [`AcpSwarmService`] construction.
pub struct SessionFactory {
    store: Arc<dyn SwarmStore>,
    config: Arc<ActorServiceConfig>,
    session_resources: Option<Arc<dyn SessionResources>>,
    subagent_reader: Arc<SubagentReader>,
    stop: CancellationToken,
}

impl SessionFactory {
    /// Cluster scope: a fresh stop ledger per actor activation.
    #[must_use]
    pub fn per_activation(
        store: Arc<dyn SwarmStore>,
        config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
    ) -> Self {
        Self::assemble(
            store,
            config,
            session_resources,
            Arc::default(),
            CancellationToken::new(),
        )
    }

    /// Mini scope: callers own one ledger and one process stop token. S3 wires
    /// the keyed directory to this entry point.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub(crate) fn shared_process(
        store: Arc<dyn SwarmStore>,
        config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
        stops: Arc<VaultHostStops>,
        stop: CancellationToken,
    ) -> Self {
        Self::assemble(store, config, session_resources, stops, stop)
    }

    fn assemble(
        store: Arc<dyn SwarmStore>,
        mut config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
        stops: Arc<VaultHostStops>,
        stop: CancellationToken,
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
        }
    }

    /// Build the executor for `key`.
    ///
    /// S2 keeps the runtime map shared inside the executor; S3 narrows it to
    /// this key.
    #[must_use]
    pub fn executor(&self, _key: LogicalId) -> AcpSwarmService {
        AcpSwarmService::assemble(
            Arc::clone(&self.store),
            Arc::clone(&self.config),
            self.session_resources.as_ref().map(Arc::clone),
            Arc::clone(&self.subagent_reader),
            self.stop.clone(),
        )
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
