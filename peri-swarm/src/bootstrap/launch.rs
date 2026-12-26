//! One process lifecycle shared by the Mini and Cluster launch modes.
//!
//! The mode supplies its service, server tasks, optional pre-serve settlement
//! and optional in-process host stop through [`super::modes::Assembly`]. This
//! module owns the common order: configuration checks, Vault runtime, bind,
//! stores, mode startup settlement, router, task supervision, signal handling,
//! drain and close. It never names a concrete ACP or Rivet service, so both
//! entries run the same lifecycle.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::maintenance::{self, Maintenance, MaintenanceOptions};
use super::modes::{self, Assembly, SessionHostStop, StartupCheck};
use super::supervise::{signal_outcome, NamedTask, TaskRole, TaskSet};
use super::{bind_listener, signal, stores, vaults, BootstrapConfig, BootstrapError};
use crate::http::{artifact_router, gateway_router, AppState};
use crate::store::process_lock::{self, ProcessLock};
use crate::store::{SwarmStateStoreConfig, SwarmStore};

/// A host can wait for a final store round trip after the turn grace.
/// Each database pool applies its own independent close budget.
const HOST_STOP_BUDGET: Duration = Duration::from_secs(30);

/// The entry resolves deployment secrets before opening any pool. Keep
/// the credential on the Cluster variant and out of Debug output.
pub(super) enum LaunchMode {
    Mini,
    #[cfg(feature = "rivet")]
    Cluster {
        token: String,
    },
}

/// Per-process inputs that are not part of [`BootstrapConfig`].
///
/// Telemetry is initialized by `main` before the entry runs. The field is only
/// compiled with the `telemetry` feature; a telemetry-free build carries an
/// empty struct and the router keeps its pre-telemetry shape.
pub(super) struct LaunchEnv {
    #[cfg(feature = "telemetry")]
    pub(super) telemetry: Option<crate::telemetry::HttpTelemetry>,
    #[cfg(feature = "telemetry")]
    pub(super) metrics: Option<crate::telemetry::RuntimeMetrics>,
}

impl LaunchEnv {
    /// The disabled path: no telemetry middleware or exporters.
    pub(super) const fn plain() -> Self {
        #[cfg(feature = "telemetry")]
        {
            Self {
                telemetry: None,
                metrics: None,
            }
        }
        #[cfg(not(feature = "telemetry"))]
        {
            Self {}
        }
    }

    #[cfg(feature = "telemetry")]
    pub(super) fn from_process(process: crate::telemetry::ProcessTelemetry) -> Self {
        Self {
            telemetry: process.http,
            metrics: process.metrics,
        }
    }
}

/// Run until the process is asked to stop (SIGINT/SIGTERM).
pub(super) async fn run_process(
    config: BootstrapConfig,
    mode: LaunchMode,
    env: LaunchEnv,
) -> Result<(), BootstrapError> {
    run_until(config, mode, env, signal::shutdown_signal()).await
}

/// Same process lifecycle with an injectable stop future, so tests can end the
/// run without a real signal.
pub(super) async fn run_until<F>(
    config: BootstrapConfig,
    mode: LaunchMode,
    env: LaunchEnv,
    stop: F,
) -> Result<(), BootstrapError>
where
    F: Future<Output = std::io::Result<()>>,
{
    let mini = matches!(mode, LaunchMode::Mini);
    warn_non_loopback(&config, mini);
    let mut stop = std::pin::pin!(stop);

    #[cfg(not(feature = "telemetry"))]
    let _ = env;

    let (vault_runtime, gateway_tls) = vaults::runtime_config(&config).await?;
    let (listener, bound) = bind_listener(config.bind_addr).await?;
    // Mini owns the state database for the process lifetime; Cluster keeps
    // replicas and never takes this exclusive lock. The guard is taken before
    // either store opens, so a second Mini fails at the bind→store boundary.
    let process_lock = if mini {
        Some(acquire_process_lock(&config).await?)
    } else {
        None
    };
    // The lock gets its own token: release only after host_stop and settlement.
    let lock_shutdown = CancellationToken::new();
    // Loss of ownership interrupts startup or running Mini prompts immediately.
    // On a clean exit the monitor stops only after all hosts have drained.
    let lock_failed = CancellationToken::new();
    let process_lock = match process_lock {
        Some(mut lock) => {
            tracing::info!(
                grace_ms = process_lock::TAKEOVER_GRACE.as_millis() as u64,
                "waiting for the previous Mini owner to stop before opening stores"
            );
            tokio::select! {
                result = &mut stop => {
                    lock.release().await;
                    return signal_outcome(result);
                },
                () = tokio::time::sleep(process_lock::TAKEOVER_GRACE) => {}
            }
            // The grace is not proof: verify the session survived it before
            // opening stores or settling.
            lock.check()
                .await
                .map_err(|error| BootstrapError::ProcessLock(error.to_string()))?;
            Some(lock)
        }
        None => None,
    };
    let stores = stores::Stores::open(&config).await?;
    let artifact_store: Arc<dyn SwarmStore> = stores.state.clone();
    let artifacts = match build_artifacts(&config, artifact_store) {
        Ok(artifacts) => artifacts,
        Err(error) => return stores.close(Err(error)).await,
    };
    let shutdown = CancellationToken::new();
    // The ACP client always uses HTTP loopback, even when the public
    // gateway uses Vault TLS, IPv6 or a specific non-loopback interface.
    let (artifact_listener, internal_base_url) = if artifacts.is_some() {
        match bind_listener(([127, 0, 0, 1], 0).into()).await {
            Ok((tcp, addr)) => (Some(tcp), Some(format!("http://{addr}"))),
            Err(error) => return stores.close(Err(error)).await,
        }
    } else {
        (None, None)
    };

    let assembly = match mode {
        LaunchMode::Mini => modes::assemble_mini(
            &config,
            &stores,
            vault_runtime,
            artifacts.clone(),
            internal_base_url,
            shutdown.clone(),
            lock_failed.clone(),
        ),
        #[cfg(feature = "rivet")]
        LaunchMode::Cluster { token } => {
            match modes::assemble_cluster(
                &config,
                &stores,
                vault_runtime,
                artifacts.clone(),
                internal_base_url,
                token,
                shutdown.clone(),
            ) {
                Ok(assembly) => assembly,
                Err(error) => return stores.close(Err(error)).await,
            }
        }
    };
    let Assembly {
        service,
        tasks: mode_tasks,
        startup,
        host_stop,
        stats,
        counters,
        limits,
    } = assembly;

    // The ownership lock is already held, so no successor can scan while this
    // process settles what the previous host left open (#730). Serving first
    // would report `in_progress` for a session no host can execute.
    let mut tasks = TaskSet::new();
    if let Some(mut lock) = process_lock {
        // Opening stores and assembling can take long enough to lose the lock;
        // re-check before the monitor takes ownership of the connection.
        if let Err(error) = lock.check().await {
            return stores
                .close(Err(BootstrapError::ProcessLock(error.to_string())))
                .await;
        }
        let failed = lock_failed.clone();
        let monitor_shutdown = lock_shutdown.clone();
        tasks.spawn(
            "mini process lock",
            TaskRole::Lock(BootstrapError::ProcessLock),
            async move {
                // Panics and cancellation are also a loss of ownership.
                let _on_exit = failed.drop_guard();
                process_lock::monitor(lock, monitor_shutdown).await
            },
        );
    }
    // The registry may start an engine itself. Supervise that work while
    // waiting for readiness, before admitting HTTP or claiming automation.
    for task in mode_tasks {
        tasks.add(task);
    }
    let ready = tasks
        .supervise_until(async {
            tokio::select! {
                biased;
                result = &mut stop => signal_outcome(result).map(|_| false),
                result = check_before_serving(startup, &lock_failed) => result.map(|_| true),
            }
        })
        .await;
    if !matches!(ready, Ok(true)) {
        shutdown.cancel();
        let outcome = ready.map(|_| ()).and(tasks.drain_required().await);
        lock_shutdown.cancel();
        return stores.close(outcome.and(tasks.drain_all().await)).await;
    }

    // The gateway and the automation scheduler share one service handle and one
    // state store; the scheduler never opens a second path.
    let store: Arc<dyn SwarmStore> = stores.state.clone();
    let swarm_config = Arc::new(config.swarm_config());
    let mut state = AppState::new(Arc::clone(&service), Arc::clone(&swarm_config))
        .with_registry(Arc::clone(&store))
        .with_vaults(Arc::new(crate::vaults::VaultService::new(
            Arc::clone(&store),
            config.vaults.key().cloned(),
        )));
    if let Some(artifacts) = artifacts {
        state = state.with_artifacts(artifacts);
    }
    if let Some(passthrough) = config.openai_passthrough.clone() {
        state = state.with_openai_passthrough(passthrough);
    }
    #[cfg(feature = "telemetry")]
    let state = state.with_optional_telemetry(env.telemetry);
    if let Some(tcp) = artifact_listener {
        let internal = super::ingress::with_drain(artifact_router(state.clone()), shutdown.clone());
        tasks.spawn(
            "artifact MCP loopback",
            TaskRole::Required(BootstrapError::Gateway),
            vaults::serve_gateway(tcp, internal, None, shutdown.clone()),
        );
    }
    let router = super::ingress::with_drain(gateway_router(state), shutdown.clone());

    let gateway_component = if mini {
        "swarm mini gateway"
    } else {
        "swarm gateway"
    };
    tasks.spawn(
        gateway_component,
        TaskRole::Required(BootstrapError::Gateway),
        vaults::serve_gateway(listener, router, gateway_tls, shutdown.clone()),
    );
    // Automations are enabled by default; the same switch gates the HTTP
    // routes, so a disabled deployment never spawns this task.
    if swarm_config.automations.enabled {
        tasks.spawn(
            "automation scheduler",
            TaskRole::Required(BootstrapError::Scheduler),
            crate::scheduler::run(
                Arc::clone(&service),
                Arc::clone(&store),
                Arc::clone(&swarm_config),
                shutdown.clone(),
            ),
        );
    }
    if mini && !config.dreaming.is_empty() {
        tasks.spawn(
            "memory dreaming",
            TaskRole::Optional,
            crate::memory::run(
                Arc::clone(&store),
                config.dreaming.clone(),
                shutdown.clone(),
            ),
        );
    }
    // The lock must outlive the gateway, scheduler and in-process hosts: it is
    // drained explicitly after host_stop so a successor cannot start scanning
    // and settling while the previous host is still closing.
    // Maintenance only: a panic or a failed trim is logged and never stops the
    // gateway, so this task is optional and drained last. It reads counters and
    // the state pool; it never writes either store.
    let maintenance = Arc::new(Maintenance::new(
        Arc::clone(&stats),
        counters.clone(),
        Some(Arc::clone(&stores.state)),
        #[cfg(feature = "telemetry")]
        env.metrics,
        MaintenanceOptions {
            stats_interval: config.stats_interval,
            trim_interval: maintenance::ALLOCATOR_TRIM_INTERVAL,
            limits,
        },
    ));
    tasks.add(NamedTask::new("process maintenance", TaskRole::Optional, {
        let maintenance = Arc::clone(&maintenance);
        let shutdown = shutdown.clone();
        async move { maintenance.run(shutdown).await }
    }));

    if mini {
        tracing::info!(addr = %bound, "peri-swarm mini gateway is listening");
    } else {
        tracing::info!(
            addr = %bound,
            rivet = %config.rivet.endpoint_string(),
            namespace = %config.rivet.namespace,
            pool = %config.rivet.pool,
            engine_spawn = config.rivet.engine_spawn.as_str(),
            "peri-swarm gateway is listening"
        );
    }

    let outcome = tasks.supervise(stop).await;

    shutdown.cancel();
    // Do not short circuit cleanup. Preserve the first failure while still
    // joining producers, stopping hosts and releasing ownership in order.
    let mut outcome = outcome.and(tasks.drain_required().await);
    if let Some(host_stop) = host_stop.as_deref() {
        outcome = outcome.and(stop_hosts(host_stop).await);
    }
    // Post-stop, pre-drain: hosts are gone, and the state pool is still
    // readable. `live_hosts` therefore reports 0 or the unconfirmed remainder.
    maintenance.log_snapshot("shutdown");
    // Release Mini ownership only after hosts stopped and settled their turns.
    lock_shutdown.cancel();
    outcome = outcome.and(tasks.drain_lock().await);
    outcome = outcome.and(tasks.drain_all().await);

    stores.close(outcome).await
}

/// Build the artifact service once at startup. `None` is the explicit
/// "artifacts not configured" state that keeps the four routes at
/// `503 storage_unavailable`; a configured backend that fails to initialize
/// fails startup instead of serving a half-built store.
fn build_artifacts(
    config: &BootstrapConfig,
    store: Arc<dyn SwarmStore>,
) -> Result<Option<Arc<crate::artifacts::ArtifactService>>, BootstrapError> {
    let Some(artifact_config) = config.artifacts.as_ref() else {
        return Ok(None);
    };
    let blobs = crate::artifacts::OpenDalBlobs::from_config(artifact_config)
        .map_err(|error| BootstrapError::Artifacts(error.to_string()))?;
    Ok(Some(Arc::new(crate::artifacts::ArtifactService::new(
        store,
        Arc::new(blobs),
        crate::artifacts::ArtifactOptions::from_config(artifact_config),
    ))))
}

/// The shared bind warning: without a Vault key, a non-loopback gateway has no
/// TLS of its own and the deployment Bearer is the only authentication.
fn warn_non_loopback(config: &BootstrapConfig, mini: bool) {
    if config.bind_addr.ip().is_loopback() {
        return;
    }
    if mini {
        tracing::warn!(
            bind = %config.bind_addr,
            "Mini enables host file access, plugins, hooks and local command execution. \
             Restrict this listener to the trusted operator, including when publishing container ports."
        );
    }
    if config.vaults.key().is_none() {
        tracing::warn!(
            bind = %config.bind_addr,
            "gateway binds a non-loopback address: the deployment Bearer token is the only \
             authentication and TLS must be terminated by the trusted ingress in front of \
             this process"
        );
    }
}

/// Take the Mini-only process guard on the state database.
///
/// Cluster allows replicas and must not serialize on a database lock. Mini has
/// exactly one host per state database: a second process is refused with the
/// redacted target instead of racing on the same session set.
async fn acquire_process_lock(config: &BootstrapConfig) -> Result<ProcessLock, BootstrapError> {
    let locator = &config.state_store_locator;
    let target = locator.target();
    let lock = process_lock::try_process_lock(
        &SwarmStateStoreConfig {
            locator: locator.clone(),
        },
        process_lock::PROCESS_LOCK_KEY,
    )
    .await
    .map_err(|error| BootstrapError::ProcessLock(error.to_string()))?;
    lock.ok_or(BootstrapError::DuplicateInstance { target })
}

/// A lock failure takes precedence even if another thread reports readiness
/// in the same poll.
async fn check_before_serving(
    startup: StartupCheck,
    lock_failed: &CancellationToken,
) -> Result<(), BootstrapError> {
    let lost = || {
        BootstrapError::ProcessLock(
            "the Mini ownership lock was lost before startup settlement".to_owned(),
        )
    };
    tokio::select! {
        biased;
        _ = lock_failed.cancelled() => Err(lost()),
        result = startup => {
            if lock_failed.is_cancelled() { Err(lost()) } else { result }
        },
    }
}

/// An unconfirmed stop must remain visible in the process exit code.
async fn stop_hosts(host_stop: &dyn SessionHostStop) -> Result<(), BootstrapError> {
    let reports = tokio::time::timeout(HOST_STOP_BUDGET, host_stop.stop_all())
        .await
        .map_err(|_| {
            tracing::error!("session host stop timed out");
            BootstrapError::Shutdown(format!("host stop exceeded {HOST_STOP_BUDGET:?}"))
        })?;
    let mut remaining = 0;
    for report in reports.into_iter().filter(|report| !report.complete) {
        remaining += 1;
        tracing::warn!(
            session_id = %report.session_id,
            report = report.report,
            "session stop is unconfirmed"
        );
    }
    let resident = host_stop.remaining_generations();
    if remaining != 0 || resident != 0 {
        tracing::error!(remaining, resident, "session shutdown incomplete");
        return Err(BootstrapError::Shutdown(format!(
            "{remaining} unconfirmed session stops, {resident} resident generations"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "launch_test.rs"]
mod tests;
