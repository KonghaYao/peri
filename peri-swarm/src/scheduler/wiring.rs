//! Process wiring for the automation scheduler.
//!
//! The bootstrap keeps this to one call: it passes the same `SwarmService`
//! handle the gateway serves and the deployment's single `SwarmStore`, so the
//! scheduler shares the state store and the actor boundary instead of opening
//! a second path. The returned task resolves `Ok(())` only on cancellation.

use std::sync::Arc;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::delivery::DeliveryTargets;
use super::Scheduler;
use crate::config::SwarmConfig;
use crate::service::SwarmService;
use crate::store::SwarmStore;

/// Spawn the scheduler tick loop with the deployment's switch already on.
pub fn spawn(
    service: Arc<dyn SwarmService>,
    store: Arc<dyn SwarmStore>,
    config: Arc<SwarmConfig>,
    shutdown: CancellationToken,
) -> JoinHandle<Result<(), String>> {
    let targets: Arc<dyn DeliveryTargets> = Arc::new(service);
    let scheduler = Scheduler::new(
        targets,
        store,
        config.workspace_root.clone(),
        config.automations,
    );
    tokio::spawn(async move { scheduler.run(shutdown).await })
}
