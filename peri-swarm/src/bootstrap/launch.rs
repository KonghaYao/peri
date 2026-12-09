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

use super::modes::{self, Assembly, SessionHostStartup, SessionHostStop};
use super::supervise::{NamedTask, TaskRole, TaskSet};
use super::{bind_listener, signal, stores, vaults, BootstrapConfig, BootstrapError};
use crate::http::{build_router, AppState};
use crate::store::process_lock::{self, ProcessLock};
use crate::store::{SwarmStateStoreConfig, SwarmStore};

/// How idle allocator pages are returned to the OS.
///
/// One burst of 1000 empty sessions leaves roughly 1.3 GiB of freed-but-retained
/// glibc arena pages behind. The pages are reusable by later allocations, but
/// glibc never hands them back on its own, so the process keeps that high-water
/// RSS until restarted. Ten minutes bounds the retention window without adding
/// scheduling pressure to a maintenance-only task. Both modes need it: Mini
/// hosts the same sessions in-process.
const ALLOCATOR_TRIM_INTERVAL: Duration = Duration::from_secs(600);

/// After a Mini acquires the state-store lock, wait out the previous owner's
/// fail-close window before opening stores or settling. The old owner checks
/// its lock every second and then stops hosts/settles; this grace keeps a
/// successor from scanning that shutdown window. It is a bounded mitigation,
/// not a fencing lease: a paused old process can still exceed it.
const LOCK_TAKEOVER_GRACE: Duration = Duration::from_secs(5);

/// Which deployment assembly the runner should build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LaunchMode {
    Mini,
    #[cfg(feature = "rivet")]
    Cluster,
}

/// Per-process inputs that are not part of [`BootstrapConfig`].
///
/// Telemetry is initialized by `main` before the entry runs. The field is only
/// compiled with the `telemetry` feature; a telemetry-free build carries an
/// empty struct and the router keeps its pre-telemetry shape.
pub(super) struct LaunchEnv {
    #[cfg(feature = "telemetry")]
    pub(super) telemetry: Option<crate::telemetry::HttpTelemetry>,
}

impl LaunchEnv {
    /// The disabled path: no telemetry middleware or exporters.
    pub(super) const fn plain() -> Self {
        #[cfg(feature = "telemetry")]
        {
            Self { telemetry: None }
        }
        #[cfg(not(feature = "telemetry"))]
        {
            Self {}
        }
    }

    #[cfg(feature = "telemetry")]
    pub(super) const fn with_telemetry(telemetry: Option<crate::telemetry::HttpTelemetry>) -> Self {
        Self { telemetry }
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
    warn_non_loopback(&config);

    // [Cluster] Resolve the engine token and probe an external engine before any
    // database connection exists. Neither step applies to Mini.
    #[cfg(feature = "rivet")]
    let rivet_token = resolve_engine(&config, mode).await?;
    #[cfg(not(feature = "rivet"))]
    resolve_engine(&config, mode).await?;
    #[cfg(not(feature = "telemetry"))]
    let _ = env;

    let (vault_runtime, gateway_tls) = vaults::runtime_config(&config).await?;
    let (listener, bound) = bind_listener(config.bind_addr).await?;
    // Mini owns the state database for the process lifetime; Cluster keeps
    // replicas and never takes this exclusive lock. The guard is taken before
    // either store opens, so a second Mini fails at the bind→store boundary.
    let process_lock = acquire_process_lock(&config, mode).await?;
    // The lock gets its own token: release only after host_stop and settlement.
    let lock_shutdown = CancellationToken::new();
    // Cancelled by the lock monitor when the session dies, so startup settlement
    // can abort before it writes anything.
    let lock_failed = CancellationToken::new();
    let process_lock = match process_lock {
        Some(mut lock) => {
            tracing::info!(
                grace_ms = LOCK_TAKEOVER_GRACE.as_millis() as u64,
                "waiting for the previous Mini owner to stop before opening stores"
            );
            tokio::time::sleep(LOCK_TAKEOVER_GRACE).await;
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
    let shutdown = CancellationToken::new();

    let assembly = match mode {
        LaunchMode::Mini => modes::assemble_mini(&config, &stores, vault_runtime, shutdown.clone()),
        #[cfg(feature = "rivet")]
        LaunchMode::Cluster => modes::assemble_cluster(
            &config,
            &stores,
            vault_runtime,
            rivet_token.expect("cluster mode resolves the engine token"),
            shutdown.clone(),
        ),
    };
    let Assembly {
        service,
        tasks: mode_tasks,
        startup,
        host_stop,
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
                let result = process_lock::monitor(lock, monitor_shutdown).await;
                if result.is_err() {
                    failed.cancel();
                }
                result
            },
        );
    }
    if let Err(error) = settle_before_serving(startup.as_deref(), &lock_failed).await {
        return stores.close(Err(error)).await;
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
    if let Some(passthrough) = config.openai_passthrough.clone() {
        state = state.with_openai_passthrough(passthrough);
    }
    #[cfg(feature = "telemetry")]
    let state = state.with_optional_telemetry(env.telemetry);
    let router = build_router(state);

    let gateway_component = if matches!(mode, LaunchMode::Mini) {
        "swarm mini gateway"
    } else {
        "swarm gateway"
    };
    tasks.spawn(
        gateway_component,
        TaskRole::Required(BootstrapError::Gateway),
        vaults::serve_gateway(listener, router, gateway_tls, shutdown.clone()),
    );
    for task in mode_tasks {
        tasks.add(task);
    }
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
    // The lock must outlive the gateway, scheduler and in-process hosts: it is
    // drained explicitly after host_stop so a successor cannot start scanning
    // and settling while the previous host is still closing.
    // Maintenance only: a panic or a failed trim is logged and never stops the
    // gateway, so this task is optional and drained last.
    tasks.add(NamedTask::new(
        "allocator trim",
        TaskRole::Optional,
        allocator_trim(shutdown.clone()),
    ));

    match mode {
        LaunchMode::Mini => {
            tracing::info!(addr = %bound, "peri-swarm mini gateway is listening");
        }
        #[cfg(feature = "rivet")]
        LaunchMode::Cluster => {
            tracing::info!(
                addr = %bound,
                rivet = %config.rivet.endpoint_string(),
                namespace = %config.rivet.namespace,
                pool = %config.rivet.pool,
                engine_spawn = config.rivet.engine_spawn.as_str(),
                "peri-swarm gateway is listening"
            );
        }
    }

    let outcome = tasks.supervise(stop).await;

    shutdown.cancel();
    // No automation delivery is cancelled mid-flight: the invocation lease and
    // the deterministic session/input identity make a replica restart idempotent.
    tasks.drain_required().await;
    if let Some(host_stop) = host_stop.as_deref() {
        stop_hosts(host_stop).await;
    }
    // Release Mini ownership only after hosts stopped and settled their turns.
    lock_shutdown.cancel();
    tasks.drain_lock().await;
    tasks.drain_all().await;

    stores.close(outcome).await
}

/// The shared bind warning: without a Vault key, a non-loopback gateway has no
/// TLS of its own and the deployment Bearer is the only authentication.
fn warn_non_loopback(config: &BootstrapConfig) {
    if !config.bind_addr.ip().is_loopback() && config.vaults.key().is_none() {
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
async fn acquire_process_lock(
    config: &BootstrapConfig,
    mode: LaunchMode,
) -> Result<Option<ProcessLock>, BootstrapError> {
    if mode != LaunchMode::Mini {
        return Ok(None);
    }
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
    match lock {
        Some(lock) => Ok(Some(lock)),
        None => Err(BootstrapError::DuplicateInstance { target }),
    }
}

/// [Cluster] Resolve the engine token and probe an engine this process must not
/// spawn. The token value is never logged.
#[cfg(feature = "rivet")]
async fn resolve_engine(
    config: &BootstrapConfig,
    mode: LaunchMode,
) -> Result<Option<String>, BootstrapError> {
    if mode == LaunchMode::Mini {
        return Ok(None);
    }
    let token = config
        .rivet
        .resolve_token(|name| std::env::var(name).ok())?;
    tracing::info!(
        endpoint = %config.rivet.endpoint_string(),
        namespace = %config.rivet.namespace,
        pool = %config.rivet.pool,
        engine_spawn = config.rivet.engine_spawn.as_str(),
        "rivet engine configuration"
    );
    super::preflight_external_engine(&config.rivet).await?;
    Ok(Some(token))
}

/// Mini has no engine configuration to resolve or probe.
#[cfg(not(feature = "rivet"))]
async fn resolve_engine(config: &BootstrapConfig, mode: LaunchMode) -> Result<(), BootstrapError> {
    let _ = (config, mode);
    Ok(())
}

/// Run the mode's pre-serve settlement, if it has one.
///
/// A failure closes the stores instead of serving: continuing would expose
/// turns no host can execute.
async fn settle_startup(startup: Option<&dyn SessionHostStartup>) -> Result<(), BootstrapError> {
    match startup {
        Some(startup) => startup
            .settle_previous_host()
            .await
            .map_err(BootstrapError::StaleTurnSettlement),
        None => Ok(()),
    }
}

/// Run the mode's pre-serve settlement, aborting if the ownership lock is lost.
///
/// Settlement writes assume this process owns the state database; once the lock
/// session dies, any write could race a successor.
async fn settle_before_serving(
    startup: Option<&dyn SessionHostStartup>,
    lock_failed: &CancellationToken,
) -> Result<(), BootstrapError> {
    tokio::select! {
        result = settle_startup(startup) => result,
        _ = lock_failed.cancelled() => Err(BootstrapError::ProcessLock(
            "the Mini ownership lock was lost before startup settlement".to_owned(),
        )),
    }
}

/// Stop every in-process session host and report unconfirmed stops.
async fn stop_hosts(host_stop: &dyn SessionHostStop) {
    for report in host_stop.stop_all().await {
        if !report.complete {
            tracing::warn!(
                session_id = %report.session_id,
                report = report.report,
                "session stop is unconfirmed"
            );
        }
    }
}

/// Return allocator pages periodically until the process stops.
async fn allocator_trim(shutdown: CancellationToken) -> Result<(), String> {
    let mut ticker = tokio::time::interval(ALLOCATOR_TRIM_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // `interval` fires once immediately; consume it so the first trim
    // happens one full interval after start.
    ticker.tick().await;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            _ = ticker.tick() => {
                // Blocking libc call: keep it off the reactor thread.
                if tokio::task::spawn_blocking(trim_allocator).await.is_err() {
                    tracing::warn!("allocator trim task failed");
                }
            }
        }
    }
}

/// Return free allocator pages to the OS (Linux/glibc only; a no-op elsewhere).
///
/// Only glibc retains trimmed-free arena memory after a burst; elsewhere this
/// stays a no-op so the maintenance task keeps one shape on every target.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_allocator() {
    // SAFETY: glibc's malloc_trim is thread-safe; it only returns free pages
    // to the OS and never invalidates live allocations.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_allocator() {}

#[cfg(test)]
#[path = "launch_test.rs"]
mod tests;
