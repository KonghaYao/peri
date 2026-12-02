use std::sync::Arc;

use peri_acp_types::session_resources::{SessionResources, SessionStoreShutdownPort};
use peri_resources::{
    RemoteWorkspaceEnvironment, Resources, SessionStorePoolPolicy, SessionStoreShutdownOwner,
};

use super::{vaults, BootstrapConfig, BootstrapError};
use crate::store::SwarmStateStore;

pub(super) async fn open(
    config: &BootstrapConfig,
) -> Result<
    (
        Arc<dyn SessionResources>,
        SessionStoreShutdownOwner,
        Arc<SwarmStateStore>,
    ),
    BootstrapError,
> {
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
    let (resources, shutdown) = resources.into_parts();
    match vaults::open_state_store(config).await {
        Ok(store) => Ok((resources, shutdown, Arc::new(store))),
        Err(error) => {
            if let Err(close_error) = shutdown.shutdown().await {
                tracing::warn!(error = %close_error, "remote Peri session store close failed");
            }
            Err(error)
        }
    }
}

pub(super) async fn close(
    session: SessionStoreShutdownOwner,
    state: &SwarmStateStore,
    outcome: Result<(), BootstrapError>,
) -> Result<(), BootstrapError> {
    let session_result = match session.shutdown().await {
        Ok(()) => {
            tracing::info!("remote Peri session store closed");
            Ok(())
        }
        Err(error) => {
            tracing::error!(error = %error, "remote Peri session store close failed");
            Err(BootstrapError::StoreClose(error.to_string()))
        }
    };
    let state_result = match state.close().await {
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
