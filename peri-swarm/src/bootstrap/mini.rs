//! Single-process Swarm hosting through the same API and ACP service.

use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{stores, task_end, vaults, BootstrapConfig, BootstrapError};
use crate::actor::AcpSwarmService;
use crate::http::{build_router, AppState};
use crate::service::SwarmService;
use crate::store::SwarmStore;

/// Bound for in-flight turns to write their own terminal before the close path
/// settles them. Only this wait is bounded by the grace: each settlement write
/// runs under the store budget, so a stalled state store can keep shutdown open
/// well past it (and the settlement may still fail). Whatever remains is
/// settled by the next startup scan.
const SHUTDOWN_SETTLE_GRACE: Duration = Duration::from_secs(2);

pub async fn run_mini(config: BootstrapConfig) -> Result<(), BootstrapError> {
    let listener =
        TcpListener::bind(config.bind_addr)
            .await
            .map_err(|error| BootstrapError::Bind {
                addr: config.bind_addr,
                reason: error.to_string(),
            })?;
    let (vault_runtime, gateway_tls) = vaults::runtime_config(&config).await?;
    let (resources, store_shutdown, state_store) = stores::open(&config).await?;
    let store: Arc<dyn SwarmStore> = state_store.clone();
    let local = Arc::new(AcpSwarmService::new_with_session_resources(
        store.clone(),
        config.actor_config(vault_runtime),
        Some(resources),
    ));
    // #730: Mini is one process, so before this point every persisted `running`
    // row and open turn belongs to the previous host. Settling them here is what
    // makes the first read after a restart say `idle`/`failed` instead of
    // `in_progress`.
    if let Err(error) = local.settle_ownerless_sessions().await {
        let outcome = Err(BootstrapError::StaleTurnSettlement(error.to_string()));
        return stores::close(store_shutdown, &state_store, outcome).await;
    }
    let service: Arc<dyn SwarmService> = local.clone();
    let swarm_config = Arc::new(config.swarm_config());
    let mut state = AppState::new(service.clone(), swarm_config.clone())
        .with_registry(store.clone())
        .with_vaults(Arc::new(crate::vaults::VaultService::new(
            store.clone(),
            config.vaults.key().cloned(),
        )));
    if let Some(passthrough) = config.openai_passthrough {
        state = state.with_openai_passthrough(passthrough);
    }
    let shutdown = CancellationToken::new();
    let mut gateway = tokio::spawn(vaults::serve_gateway(
        listener,
        build_router(state),
        gateway_tls,
        shutdown.clone(),
    ));
    let mut scheduler = swarm_config
        .automations
        .enabled
        .then(|| crate::scheduler::spawn(service, store, swarm_config, shutdown.clone()));
    tracing::info!(addr = %config.bind_addr, "peri-swarm mini gateway is listening");
    let mut completed = false;
    let outcome = tokio::select! {
        result = &mut gateway => {
            completed = true;
            Err(BootstrapError::Gateway(task_end("swarm mini gateway", result)))
        }
        signal = shutdown_signal() => signal.map_err(|error| BootstrapError::Signal(error.to_string())),
    };
    shutdown.cancel();
    if let Some(task) = scheduler.as_mut() {
        drain("automation scheduler", task).await;
    }
    // #730: with a writable state store a clean SIGTERM must not leave
    // `running + in_progress`. The child close fails the in-flight prompt; turns
    // still open after the bounded grace are settled as host-exited before the
    // store closes. A stalled store can outlast that grace; the next startup
    // settlement covers what was left.
    for report in local.shutdown_all_and_settle(SHUTDOWN_SETTLE_GRACE).await {
        if !report.complete {
            tracing::warn!(session_id = %report.session_id, report = report.report, "session stop is unconfirmed");
        }
    }
    if !completed {
        drain("swarm mini gateway", &mut gateway).await;
    }
    stores::close(store_shutdown, &state_store, outcome).await
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

/// Wait for a cancelled server task to finish its graceful shutdown.
pub(super) async fn drain(component: &'static str, task: &mut JoinHandle<Result<(), String>>) {
    match tokio::time::timeout(Duration::from_secs(10), &mut *task).await {
        Ok(Ok(Ok(()))) => tracing::debug!(component, "task stopped"),
        Ok(Ok(Err(error))) => tracing::warn!(component, error, "task stopped with an error"),
        Ok(Err(error)) => tracing::warn!(component, error = %error, "task join failed"),
        Err(_) => {
            tracing::warn!(
                component,
                "task did not stop within the grace period; aborting"
            );
            task.abort();
        }
    }
}
