//! One process lifecycle shared by the Mini and Cluster launch modes.
//!
//! The mode supplies its service, server tasks and optional in-process host
//! stop through [`super::modes::Assembly`]. This module owns the common order:
//! configuration checks, Vault runtime, bind, stores, router, task supervision,
//! signal handling, drain and close. It never names a concrete ACP or Rivet
//! service, so both entries run the same lifecycle.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::select_all;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::modes::{self, Assembly, NamedTask, SessionHostStop, TaskResult};
use super::tasks::{drain, task_end};
use super::{bind_listener, signal, stores, vaults, BootstrapConfig, BootstrapError};
use crate::http::{build_router, AppState};
use crate::store::SwarmStore;

/// How idle allocator pages are returned to the OS.
///
/// One burst of 1000 empty sessions leaves roughly 1.3 GiB of freed-but-retained
/// glibc arena pages behind. The pages are reusable by later allocations, but
/// glibc never hands them back on its own, so the process keeps that high-water
/// RSS until restarted. Ten minutes bounds the retention window without adding
/// scheduling pressure to a maintenance-only task. Both modes need it: Mini
/// hosts the same sessions in-process.
const ALLOCATOR_TRIM_INTERVAL: Duration = Duration::from_secs(600);

/// Which deployment assembly the runner should build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LaunchMode {
    Mini,
    #[cfg(feature = "full")]
    Cluster,
}

/// Per-process inputs that are not part of [`BootstrapConfig`].
///
/// Telemetry is initialized by `main` before the entry runs; Mini keeps the
/// disabled path, so the field is only compiled into the full build.
pub(super) struct LaunchEnv {
    #[cfg(feature = "full")]
    pub(super) telemetry: Option<crate::telemetry::HttpTelemetry>,
}

impl LaunchEnv {
    /// The disabled path: no telemetry middleware or exporters.
    pub(super) const fn plain() -> Self {
        #[cfg(feature = "full")]
        {
            Self { telemetry: None }
        }
        #[cfg(not(feature = "full"))]
        {
            Self {}
        }
    }

    #[cfg(feature = "full")]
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
    #[cfg(feature = "full")]
    let rivet_token = resolve_engine(&config, mode).await?;
    #[cfg(not(feature = "full"))]
    {
        resolve_engine(&config, mode).await?;
        let _ = env;
    }

    let (vault_runtime, gateway_tls) = vaults::runtime_config(&config).await?;
    let (listener, bound) = bind_listener(config.bind_addr).await?;
    // P1b4 预留：Mini 的进程期 advisory lock 在打开数据库前取得，失联即停止新准入。
    let stores = stores::Stores::open(&config).await?;
    let shutdown = CancellationToken::new();

    let assembly = match mode {
        LaunchMode::Mini => modes::assemble_mini(&config, &stores, vault_runtime),
        #[cfg(feature = "full")]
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
        host_stop,
    } = assembly;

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
    #[cfg(feature = "full")]
    let state = state.with_optional_telemetry(env.telemetry);
    let router = build_router(state);

    let gateway_component = if matches!(mode, LaunchMode::Mini) {
        "swarm mini gateway"
    } else {
        "swarm gateway"
    };
    let mut server_tasks = Vec::with_capacity(1 + mode_tasks.len());
    server_tasks.push(NamedTask::new(
        gateway_component,
        BootstrapError::Gateway,
        tokio::spawn(vaults::serve_gateway(
            listener,
            router,
            gateway_tls,
            shutdown.clone(),
        )),
    ));
    server_tasks.extend(mode_tasks);
    // Automations are enabled by default; the same switch gates the HTTP
    // routes, so a disabled deployment never spawns this task.
    let mut scheduler_task = swarm_config.automations.enabled.then(|| {
        crate::scheduler::spawn(
            Arc::clone(&service),
            Arc::clone(&store),
            Arc::clone(&swarm_config),
            shutdown.clone(),
        )
    });
    // Maintenance only: a panic or a failed trim is logged and never stops the
    // gateway, so this task is drained on shutdown but not selected on.
    let mut trim_task = spawn_allocator_trim(shutdown.clone());

    match mode {
        LaunchMode::Mini => {
            tracing::info!(addr = %bound, "peri-swarm mini gateway is listening");
        }
        #[cfg(feature = "full")]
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

    let mut completed = None;
    let outcome = tokio::select! {
        result = stop => match result {
            Ok(()) => {
                tracing::info!("shutdown signal received");
                Ok(())
            }
            Err(error) => Err(signal::signal_error(error)),
        },
        exit = wait_any(&mut server_tasks) => {
            completed = Some(exit.index);
            Err((exit.failure)(task_end(exit.component, exit.result)))
        }
    };

    shutdown.cancel();
    for (index, task) in server_tasks.iter_mut().enumerate() {
        if Some(index) == completed {
            continue;
        }
        drain(task.component, &mut task.handle).await;
    }
    if let Some(task) = scheduler_task.as_mut() {
        // No delivery is cancelled mid-flight: the lease and the deterministic
        // session/input identity make a replica restart idempotent.
        drain("automation scheduler", task).await;
    }
    if let Some(host_stop) = host_stop.as_deref() {
        stop_hosts(host_stop).await;
    }
    drain("allocator trim", &mut trim_task).await;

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

/// [Cluster] Resolve the engine token and probe an engine this process must not
/// spawn. The token value is never logged.
#[cfg(feature = "full")]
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
#[cfg(not(feature = "full"))]
async fn resolve_engine(config: &BootstrapConfig, mode: LaunchMode) -> Result<(), BootstrapError> {
    let _ = (config, mode);
    Ok(())
}

/// One finished server task, copied out of the task list before the runner
/// borrows it again.
struct TaskExit {
    index: usize,
    component: &'static str,
    failure: fn(String) -> BootstrapError,
    result: TaskResult,
}

/// Wait for the first of the mode's server tasks to finish; with none, wait
/// forever so the signal branch stays the only exit.
async fn wait_any(tasks: &mut [NamedTask]) -> TaskExit {
    if tasks.is_empty() {
        return std::future::pending().await;
    }
    let (result, index, _) = select_all(tasks.iter_mut().map(|task| &mut task.handle)).await;
    let task = &tasks[index];
    TaskExit {
        index,
        component: task.component,
        failure: task.failure,
        result,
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

/// Spawn the periodic allocator trim on the process shutdown token.
fn spawn_allocator_trim(shutdown: CancellationToken) -> JoinHandle<Result<(), String>> {
    tokio::spawn(async move {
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
    })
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
