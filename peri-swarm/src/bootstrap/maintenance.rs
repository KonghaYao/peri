//! Periodic process maintenance: allocator trim and runtime snapshots.
//!
//! One task per process, started by the shared runner and cancelled before the
//! stores close. It only reads counters, directory gauges and the state pool;
//! it never writes a database. Both schedules use an explicit `now + period`
//! deadline after each firing, so a long pause (a stalled trim or a suspended
//! process) runs once instead of replaying missed ticks. Cancellation ends the
//! wait immediately; an in-flight blocking trim is detached rather than
//! awaited.
//!
//! The final snapshot is not taken here: the runner calls [`Maintenance::log_snapshot`]
//! once after `host_stop`, while the state pool is still readable.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::observability::{
    CounterSnapshot, LifecycleCounters, LimitsSnapshot, PoolSnapshot, RuntimeSnapshot, StatsSource,
};
use crate::store::SwarmStateStore;

/// How idle allocator pages are returned to the OS.
///
/// One burst of 1000 empty sessions leaves roughly 1.3 GiB of freed-but-retained
/// glibc arena pages behind. The pages are reusable by later allocations, but
/// glibc never hands them back on its own, so the process keeps that high-water
/// RSS until restarted. Ten minutes bounds the retention window without adding
/// scheduling pressure to a maintenance-only task. Both modes need it: Mini
/// hosts the same sessions in-process.
pub(crate) const ALLOCATOR_TRIM_INTERVAL: Duration = Duration::from_secs(600);

/// Inputs the runner fixes before spawning the maintenance task.
pub(crate) struct MaintenanceOptions {
    /// `None` disables the periodic snapshot (`PERI_SWARM_STATS_INTERVAL_SECS=0`).
    pub(crate) stats_interval: Option<Duration>,
    pub(crate) trim_interval: Duration,
    pub(crate) limits: LimitsSnapshot,
}

/// Shared handles of the one maintenance task plus the post-stop snapshot.
pub(crate) struct Maintenance {
    stats: Arc<dyn StatsSource>,
    counters: LifecycleCounters,
    state: Option<Arc<SwarmStateStore>>,
    #[cfg(feature = "telemetry")]
    metrics: Option<crate::telemetry::RuntimeMetrics>,
    options: MaintenanceOptions,
    trims: AtomicU64,
    snapshots: AtomicU64,
}

impl Maintenance {
    pub(crate) fn new(
        stats: Arc<dyn StatsSource>,
        counters: LifecycleCounters,
        state: Option<Arc<SwarmStateStore>>,
        #[cfg(feature = "telemetry")] metrics: Option<crate::telemetry::RuntimeMetrics>,
        options: MaintenanceOptions,
    ) -> Self {
        Self {
            stats,
            counters,
            state,
            #[cfg(feature = "telemetry")]
            metrics,
            options,
            trims: AtomicU64::new(0),
            snapshots: AtomicU64::new(0),
        }
    }

    /// Run trims and snapshots until `shutdown` is cancelled.
    pub(crate) async fn run(&self, shutdown: CancellationToken) -> Result<(), String> {
        let trim_interval = self.options.trim_interval;
        let mut next_trim = tokio::time::Instant::now() + trim_interval;
        let mut next_stats = self
            .options
            .stats_interval
            .map(|period| (tokio::time::Instant::now() + period, period));
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                () = tokio::time::sleep_until(next_trim) => {
                    // A missed tick is skipped, never replayed in a burst.
                    next_trim = tokio::time::Instant::now() + trim_interval;
                    self.trim_once(&shutdown).await;
                }
                () = wait_until(next_stats), if next_stats.is_some() => {
                    if let Some((deadline, period)) = next_stats.as_mut() {
                        *deadline = tokio::time::Instant::now() + *period;
                    }
                    self.log_snapshot("periodic");
                }
            }
        }
    }

    /// Return free allocator pages once.
    async fn trim_once(&self, shutdown: &CancellationToken) {
        let run = self.trims.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::trace!(run, "allocator trim started");
        let trim = tokio::task::spawn_blocking(trim_allocator);
        tokio::select! {
            () = shutdown.cancelled() => {
                // The blocking call cannot be interrupted; detaching the handle
                // keeps shutdown bounded and lets the pages be returned late.
            }
            joined = trim => {
                if joined.is_err() {
                    tracing::warn!("allocator trim task failed");
                }
            }
        }
    }

    /// Emit one snapshot line (`phase` names the trigger) and record gauges.
    pub(crate) fn log_snapshot(&self, phase: &'static str) {
        let counters = self.counters.snapshot();
        let snapshot = self.snapshot_from(&counters);
        let count = self.snapshots.fetch_add(1, Ordering::Relaxed) + 1;
        match serde_json::to_string(&snapshot) {
            Ok(json) => tracing::info!(
                target: "peri_swarm::maintenance",
                phase,
                snapshots = count,
                snapshot = %json,
                "runtime snapshot"
            ),
            Err(error) => tracing::warn!(
                target: "peri_swarm::maintenance",
                phase,
                %error,
                "runtime snapshot serialization failed"
            ),
        }
        #[cfg(feature = "telemetry")]
        if let Some(metrics) = &self.metrics {
            metrics.record(&snapshot, &counters);
        }
    }

    /// Read the current snapshot without emitting it (tests read this; the
    /// periodic and shutdown paths share the counters with the metrics).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn snapshot(&self) -> RuntimeSnapshot {
        self.snapshot_from(&self.counters.snapshot())
    }

    fn snapshot_from(&self, counters: &CounterSnapshot) -> RuntimeSnapshot {
        let pool = self.state.as_ref().map(|state| {
            let stats = state.pool_stats();
            PoolSnapshot {
                size: stats.size,
                idle: stats.num_idle,
                max: stats.max,
            }
        });
        RuntimeSnapshot::collect(self.stats.as_ref(), counters, pool, &self.options.limits)
    }
}

async fn wait_until(deadline: Option<(tokio::time::Instant, Duration)>) {
    match deadline {
        Some((deadline, _)) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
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
#[path = "maintenance_test.rs"]
mod tests;
