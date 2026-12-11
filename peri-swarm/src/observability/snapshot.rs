//! The stable runtime snapshot schema (`report_version = 1`).
//!
//! Every key is always present. A field that does not apply to the mode is
//! `null`, never `0`: "unavailable" must not read as "none". Values come only
//! from enums, counters, directory gauges and process facts, so a snapshot can
//! be diffed between two runs without containing a session identity, tool name,
//! URL or credential.

use serde::Serialize;

use super::{
    read_footprint, CounterSnapshot, DirectorySnapshot, Mode, ProcessFootprint, StatsSource,
};

/// Bumped only when a field is added, removed or re-typed; never for a value.
pub const REPORT_VERSION: u32 = 1;

/// One complete process observation.
#[derive(Clone, Debug, Serialize)]
pub struct RuntimeSnapshot {
    pub report_version: u32,
    pub mode: Mode,
    pub scheduling: SchedulingSnapshot,
    pub work: WorkSnapshot,
    pub streams: StreamsSnapshot,
    pub close: CloseSnapshot,
    pub process: ProcessFootprint,
    pub pools: PoolsSnapshot,
    pub limits: LimitsSnapshot,
    pub features: FeaturesSnapshot,
}

/// Resident scheduling state; directory-derived fields are `null` in Cluster.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct SchedulingSnapshot {
    pub resident_keys: Option<u64>,
    pub live_hosts: u64,
    pub retiring: Option<u64>,
    pub stop_unconfirmed: Option<u64>,
    pub generations: Option<u64>,
    pub armed_deadlines: Option<u64>,
}

/// Work in flight. Command/admission gauges are Mini-only.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct WorkSnapshot {
    pub active_turns: u64,
    pub active_commands: Option<u64>,
    pub waiting_commands: Option<u64>,
    pub admission_active: Option<u64>,
    pub admission_waiting: Option<u64>,
    pub waiting_init: u64,
    pub managed_tasks: u64,
}

/// Stream fan-out health.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct StreamsSnapshot {
    pub subscribers: u64,
    pub gaps_total: u64,
    pub lagged_events_total: u64,
}

/// Stop proofs since process start.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct CloseSnapshot {
    pub stops_total: u64,
    pub stop_unconfirmed_total: u64,
    pub idle_retired_total: u64,
}

/// One SQLx pool reading. Session-store counters are not exposed by
/// `peri-resources`, so that field stays `null` (design §P5 assumption 5).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct PoolSnapshot {
    pub size: u32,
    pub idle: u32,
    pub max: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct PoolsSnapshot {
    pub state_store: Option<PoolSnapshot>,
    pub session_store: Option<PoolSnapshot>,
}

/// Configured bounds the process is running with.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct LimitsSnapshot {
    pub max_initializing: Option<u64>,
    pub max_init_waiters: Option<u64>,
    pub channel_capacity: u64,
    pub max_subscriptions: u64,
    pub maintenance_trim_secs: u64,
    pub stats_interval_secs: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct FeaturesSnapshot {
    pub rivet: bool,
    pub telemetry: bool,
}

impl RuntimeSnapshot {
    /// Read one observation. `counters` is read once by the caller so a
    /// long-running snapshot cannot mix two counter readings.
    #[must_use]
    pub fn collect(
        stats: &dyn StatsSource,
        counters: &CounterSnapshot,
        state_pool: Option<PoolSnapshot>,
        limits: &LimitsSnapshot,
    ) -> Self {
        let directory = stats.directory();
        Self {
            report_version: REPORT_VERSION,
            mode: stats.mode(),
            scheduling: SchedulingSnapshot {
                resident_keys: directory.map(|d| d.resident_keys),
                live_hosts: counters.live_hosts,
                retiring: directory.map(|d| d.retiring),
                stop_unconfirmed: directory.map(|d| d.stop_unconfirmed),
                generations: directory.map(|d| d.generations),
                armed_deadlines: directory.map(|d| d.armed_deadlines),
            },
            work: WorkSnapshot {
                active_turns: counters.active_turns,
                active_commands: directory.map(|d: DirectorySnapshot| d.active_commands),
                waiting_commands: directory.map(|d| d.waiting_commands),
                admission_active: directory.map(|d| d.admission_active),
                admission_waiting: directory.map(|d| d.admission_waiting),
                waiting_init: counters.waiting_init,
                managed_tasks: counters.managed_tasks,
            },
            streams: StreamsSnapshot {
                subscribers: counters.subscribers,
                gaps_total: counters.gaps_total(),
                lagged_events_total: counters.lagged_events_total,
            },
            close: CloseSnapshot {
                stops_total: counters.stops_total(),
                stop_unconfirmed_total: counters.stop_unconfirmed_total(),
                idle_retired_total: counters.idle_retired_total(),
            },
            process: read_footprint(),
            pools: PoolsSnapshot {
                state_store: state_pool,
                session_store: None,
            },
            limits: *limits,
            features: FeaturesSnapshot {
                rivet: cfg!(feature = "rivet"),
                telemetry: cfg!(feature = "telemetry"),
            },
        }
    }
}
