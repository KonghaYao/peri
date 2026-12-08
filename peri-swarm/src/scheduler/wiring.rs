//! Process wiring for the automation scheduler.
//!
//! The bootstrap keeps this to one call: it passes the same `SwarmService`
//! handle the gateway serves and the deployment's single `SwarmStore`, so the
//! scheduler shares the state store and the actor boundary instead of opening
//! a second path. The loop resolves `Ok(())` only on cancellation.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::delivery::DeliveryTargets;
use super::Scheduler;
use crate::config::{AutomationsConfig, SwarmConfig};
use crate::domain::SwarmError;
use crate::service::SwarmService;
use crate::store::SwarmStore;

/// Spawn the scheduler tick loop with the deployment's switch already on.
pub fn spawn(
    service: Arc<dyn SwarmService>,
    store: Arc<dyn SwarmStore>,
    config: Arc<SwarmConfig>,
    shutdown: CancellationToken,
) -> JoinHandle<Result<(), String>> {
    tokio::spawn(run(service, store, config, shutdown))
}

/// Run the scheduler tick loop until cancellation.
///
/// [`spawn`] starts this future; the process runner awaits it directly inside
/// its supervised task set instead of spawning a second task.
pub(crate) async fn run(
    service: Arc<dyn SwarmService>,
    store: Arc<dyn SwarmStore>,
    config: Arc<SwarmConfig>,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let targets: Arc<dyn DeliveryTargets> = Arc::new(service);
    let scheduler = Scheduler::new(
        targets,
        store,
        config.workspace_root.clone(),
        config.automations,
    );
    scheduler.run(shutdown).await
}

/// Run exactly one scheduler tick at `now`.
///
/// [`spawn`] is the production loop; this entry lets deployment tests drive a
/// tick deterministically instead of waiting for the configured interval. It
/// builds the same [`Scheduler`] from the same arguments, so no second delivery
/// path exists.
#[doc(hidden)]
pub async fn run_once(
    service: Arc<dyn SwarmService>,
    store: Arc<dyn SwarmStore>,
    workspace_root: PathBuf,
    config: AutomationsConfig,
    now: i64,
) -> Result<(), SwarmError> {
    let targets: Arc<dyn DeliveryTargets> = Arc::new(service);
    Scheduler::new(targets, store, workspace_root, config)
        .run_once(now)
        .await
}
