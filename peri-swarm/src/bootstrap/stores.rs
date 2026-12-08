use std::sync::Arc;

use peri_acp_types::session_resources::{SessionResources, SessionStoreShutdownPort};
use peri_resources::{
    RemoteWorkspaceEnvironment, Resources, SessionStorePoolPolicy, SessionStoreShutdownOwner,
};

use super::{vaults, BootstrapConfig, BootstrapError};
use crate::store::SwarmStateStore;

/// The two remote stores one process owns: the session facade with its single
/// close right, and the independent Swarm state store.
///
/// Opening is ordered (session first, state second) and closing is its exact
/// reverse, so a half-open start never leaves a state pool behind. The gateway
/// address is claimed by the caller **before** this is opened; a bind conflict
/// therefore cannot reach either database.
pub(super) struct Stores {
    pub(super) resources: Arc<dyn SessionResources>,
    pub(super) session: SessionStoreShutdownOwner,
    pub(super) state: Arc<SwarmStateStore>,
}

impl Stores {
    pub(super) async fn open(config: &BootstrapConfig) -> Result<Self, BootstrapError> {
        let environment = RemoteWorkspaceEnvironment::virtual_workspace(
            &config.machine_id.to_string(),
            config.workspace_root.clone(),
        )
        .map_err(|error| BootstrapError::Environment(error.to_string()))?;
        tracing::info!(
            bind = %config.bind_addr,
            engine = %config.store_engine,
            machine_id = %config.machine_id,
            "opening the remote Peri session store"
        );
        // Deployment-wide facade. 32 is a pool cap, not a reservation.
        let resources = Resources::open_deployment_in_remote_environment_with_pool(
            &config.session_store_deployment(),
            environment,
            SessionStorePoolPolicy::new(32),
        )
        .await
        .map_err(|error| BootstrapError::StoreOpen(format!("{error:#}")))?;
        let (resources, session) = resources.into_parts();
        match vaults::open_state_store(config).await {
            Ok(state) => Ok(Self {
                resources,
                session,
                state: Arc::new(state),
            }),
            Err(error) => {
                if let Err(close_error) = session.shutdown().await {
                    tracing::warn!(error = %close_error, "remote Peri session store close failed");
                }
                Err(error)
            }
        }
    }

    /// Close in reverse order: the session facade first, then the state store.
    /// The state close still runs when the session close fails, and a startup
    /// error (the reason this process is stopping) outranks both close errors.
    pub(super) async fn close(
        self,
        outcome: Result<(), BootstrapError>,
    ) -> Result<(), BootstrapError> {
        let session_result = match self.session.shutdown().await {
            Ok(()) => {
                tracing::info!("remote Peri session store closed");
                Ok(())
            }
            Err(error) => {
                tracing::error!(error = %error, "remote Peri session store close failed");
                Err(BootstrapError::StoreClose(error.to_string()))
            }
        };
        let state_result = match self.state.close().await {
            Ok(()) => {
                tracing::info!("swarm state store closed");
                Ok(())
            }
            Err(error) => {
                tracing::error!(error = %error, "swarm state store close failed");
                Err(BootstrapError::StateStoreClose(error.to_string()))
            }
        };
        outcome.and(session_result).and(state_result)
    }
}
