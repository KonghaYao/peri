//! Process-local lifecycle counters and the runtime snapshot built from them.
//!
//! Every counter is an observation: it never gates admission, retirement or a
//! turn result. Starts and finishes are recorded from the single place that
//! already owns the transition (turn gate, init gate, managed task, activity
//! lease, stream hub), so Mini and Cluster report the same schema from the same
//! code. Counters saturate instead of wrapping; a release without a matching
//! start is counted as an anomaly rather than corrupting the gauge.
//!
//! The snapshot intentionally carries no session identity, tool name, URL or
//! credential: it is built only from enums, counters, directory gauges and
//! process facts (see [`RuntimeSnapshot`]).

mod footprint;
mod snapshot;

pub use footprint::{read_footprint, ProcessFootprint};
pub use snapshot::{
    CloseSnapshot, LimitsSnapshot, PoolSnapshot, PoolsSnapshot, RuntimeSnapshot,
    SchedulingSnapshot, StreamsSnapshot, WorkSnapshot,
};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::domain::GapReason;

/// Which deployment assembled the process.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Mini,
    Cluster,
}

impl Mode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mini => "mini",
            Self::Cluster => "cluster",
        }
    }
}

/// Why a generation was stopped; one variant per [`CloseReason`] spelling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopReason {
    Idle,
    Delete,
    ProcessExit,
    HostLost,
}

impl StopReason {
    pub const ALL: [Self; 4] = [Self::Idle, Self::Delete, Self::ProcessExit, Self::HostLost];

    pub const fn index(self) -> usize {
        match self {
            Self::Idle => 0,
            Self::Delete => 1,
            Self::ProcessExit => 2,
            Self::HostLost => 3,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Delete => "delete",
            Self::ProcessExit => "process_exit",
            Self::HostLost => "host_lost",
        }
    }
}

/// Whether a stop proof was complete.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopOutcome {
    Confirmed,
    Unconfirmed,
}

impl StopOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Unconfirmed => "unconfirmed",
        }
    }
}

/// The five broadcast gap reasons; only the enum reaches metrics as a label.
const GAP_REASONS: usize = 5;

pub const fn gap_index(reason: GapReason) -> usize {
    match reason {
        GapReason::Lag => 0,
        GapReason::Transport => 1,
        GapReason::HostGone => 2,
        GapReason::Deleted => 3,
        GapReason::Capacity => 4,
    }
}

/// Stable `reason` label for gap counters.
#[must_use]
pub const fn gap_label(reason: GapReason) -> &'static str {
    match reason {
        GapReason::Lag => "lag",
        GapReason::Transport => "transport",
        GapReason::HostGone => "host_gone",
        GapReason::Deleted => "deleted",
        GapReason::Capacity => "capacity",
    }
}

/// Confirmed and unconfirmed stops of one reason.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StopCounts {
    pub confirmed: u64,
    pub unconfirmed: u64,
}

/// A consistent-enough reading of every lifecycle counter.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CounterSnapshot {
    pub live_hosts: u64,
    pub hosts_started_total: u64,
    pub hosts_stopped_total: u64,
    pub active_turns: u64,
    pub turns_started_total: u64,
    pub turns_finished_total: u64,
    pub waiting_init: u64,
    pub init_waits_total: u64,
    pub managed_tasks: u64,
    pub managed_tasks_total: u64,
    pub subscribers: u64,
    pub subscriptions_total: u64,
    pub commits_active: u64,
    pub commits_total: u64,
    pub approvals_active: u64,
    pub approvals_total: u64,
    pub stop_writes_active: u64,
    pub stop_writes_total: u64,
    pub gaps_by_reason: [u64; GAP_REASONS],
    pub lagged_events_total: u64,
    pub stops_by_reason: [StopCounts; 4],
    pub anomalies: u64,
}

impl CounterSnapshot {
    #[must_use]
    pub fn gaps_total(&self) -> u64 {
        self.gaps_by_reason.iter().sum()
    }

    #[must_use]
    pub fn stops_total(&self) -> u64 {
        self.stops_by_reason
            .iter()
            .map(|counts| counts.confirmed + counts.unconfirmed)
            .sum()
    }

    #[must_use]
    pub fn stop_unconfirmed_total(&self) -> u64 {
        self.stops_by_reason
            .iter()
            .map(|counts| counts.unconfirmed)
            .sum()
    }

    #[must_use]
    pub fn idle_retired_total(&self) -> u64 {
        self.stops_by_reason[StopReason::Idle.index()].confirmed
    }
}

#[derive(Debug, Default)]
struct ActivityCounters {
    active: AtomicU64,
    total: AtomicU64,
}

impl ActivityCounters {
    fn started(&self) {
        self.active.fetch_add(1, Ordering::Relaxed);
        self.total.fetch_add(1, Ordering::Relaxed);
    }

    fn finished(&self, anomalies: &AtomicU64) {
        decrement(&self.active, anomalies);
    }

    fn snapshot(&self) -> (u64, u64) {
        (
            self.active.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
}

#[derive(Debug, Default)]
struct CounterSet {
    live_hosts: AtomicU64,
    hosts_started_total: AtomicU64,
    hosts_stopped_total: AtomicU64,
    active_turns: AtomicU64,
    turns_started_total: AtomicU64,
    turns_finished_total: AtomicU64,
    waiting_init: AtomicU64,
    init_waits_total: AtomicU64,
    managed_tasks: AtomicU64,
    managed_tasks_total: AtomicU64,
    subscribers: AtomicU64,
    subscriptions_total: AtomicU64,
    commits: ActivityCounters,
    approvals: ActivityCounters,
    stop_writes: ActivityCounters,
    gaps: [AtomicU64; GAP_REASONS],
    lagged_events: AtomicU64,
    stops: [StopCountsAtomics; 4],
    anomalies: AtomicU64,
}

#[derive(Debug, Default)]
struct StopCountsAtomics {
    confirmed: AtomicU64,
    unconfirmed: AtomicU64,
}

impl StopCountsAtomics {
    fn snapshot(&self) -> StopCounts {
        StopCounts {
            confirmed: self.confirmed.load(Ordering::Relaxed),
            unconfirmed: self.unconfirmed.load(Ordering::Relaxed),
        }
    }
}

/// One process-wide set of lifecycle counters.
///
/// Cloning keeps the same set; Mini builds one per process and the installed
/// deployment builds one for every actor of this process, never one per actor
/// activation.
#[derive(Clone, Debug, Default)]
pub struct LifecycleCounters(Arc<CounterSet>);

impl LifecycleCounters {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn host_started(&self) {
        self.0.live_hosts.fetch_add(1, Ordering::Relaxed);
        self.0.hosts_started_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn host_stopped(&self) {
        decrement(&self.0.live_hosts, &self.0.anomalies);
        self.0.hosts_stopped_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn turn_started(&self) {
        self.0.active_turns.fetch_add(1, Ordering::Relaxed);
        self.0.turns_started_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn turn_finished(&self) {
        decrement(&self.0.active_turns, &self.0.anomalies);
        self.0.turns_finished_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn init_wait_started(&self) {
        self.0.waiting_init.fetch_add(1, Ordering::Relaxed);
        self.0.init_waits_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn init_wait_finished(&self) {
        decrement(&self.0.waiting_init, &self.0.anomalies);
    }

    pub fn managed_task_started(&self) {
        self.0.managed_tasks.fetch_add(1, Ordering::Relaxed);
        self.0.managed_tasks_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn managed_task_finished(&self) {
        decrement(&self.0.managed_tasks, &self.0.anomalies);
    }

    pub fn subscription_opened(&self) {
        self.0.subscribers.fetch_add(1, Ordering::Relaxed);
        self.0.subscriptions_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn subscription_closed(&self) {
        decrement(&self.0.subscribers, &self.0.anomalies);
    }

    pub fn commit_started(&self) {
        self.0.commits.started();
    }

    pub fn commit_finished(&self) {
        self.0.commits.finished(&self.0.anomalies);
    }

    pub fn approval_started(&self) {
        self.0.approvals.started();
    }

    pub fn approval_finished(&self) {
        self.0.approvals.finished(&self.0.anomalies);
    }

    pub fn stop_write_started(&self) {
        self.0.stop_writes.started();
    }

    pub fn stop_write_finished(&self) {
        self.0.stop_writes.finished(&self.0.anomalies);
    }

    pub fn gap_recorded(&self, reason: GapReason) {
        self.0.gaps[gap_index(reason)].fetch_add(1, Ordering::Relaxed);
    }

    pub fn lag_recorded(&self, skipped: u64) {
        self.0.lagged_events.fetch_add(skipped, Ordering::Relaxed);
    }

    pub fn stop_recorded(&self, reason: StopReason, outcome: StopOutcome) {
        let counts = &self.0.stops[reason.index()];
        let target = match outcome {
            StopOutcome::Confirmed => &counts.confirmed,
            StopOutcome::Unconfirmed => &counts.unconfirmed,
        };
        target.fetch_add(1, Ordering::Relaxed);
    }

    #[must_use]
    pub fn snapshot(&self) -> CounterSnapshot {
        let (commits_active, commits_total) = self.0.commits.snapshot();
        let (approvals_active, approvals_total) = self.0.approvals.snapshot();
        let (stop_writes_active, stop_writes_total) = self.0.stop_writes.snapshot();
        CounterSnapshot {
            live_hosts: self.0.live_hosts.load(Ordering::Relaxed),
            hosts_started_total: self.0.hosts_started_total.load(Ordering::Relaxed),
            hosts_stopped_total: self.0.hosts_stopped_total.load(Ordering::Relaxed),
            active_turns: self.0.active_turns.load(Ordering::Relaxed),
            turns_started_total: self.0.turns_started_total.load(Ordering::Relaxed),
            turns_finished_total: self.0.turns_finished_total.load(Ordering::Relaxed),
            waiting_init: self.0.waiting_init.load(Ordering::Relaxed),
            init_waits_total: self.0.init_waits_total.load(Ordering::Relaxed),
            managed_tasks: self.0.managed_tasks.load(Ordering::Relaxed),
            managed_tasks_total: self.0.managed_tasks_total.load(Ordering::Relaxed),
            subscribers: self.0.subscribers.load(Ordering::Relaxed),
            subscriptions_total: self.0.subscriptions_total.load(Ordering::Relaxed),
            commits_active,
            commits_total,
            approvals_active,
            approvals_total,
            stop_writes_active,
            stop_writes_total,
            gaps_by_reason: std::array::from_fn(|index| self.0.gaps[index].load(Ordering::Relaxed)),
            lagged_events_total: self.0.lagged_events.load(Ordering::Relaxed),
            stops_by_reason: self.0.stops.each_ref().map(StopCountsAtomics::snapshot),
            anomalies: self.0.anomalies.load(Ordering::Relaxed),
        }
    }
}

fn decrement(counter: &AtomicU64, anomalies: &AtomicU64) {
    // `fetch_update` keeps the gauge non-negative; a second release without a
    // matching start is observable instead of wrapping to `u64::MAX`.
    if counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_sub(1)
        })
        .is_err()
    {
        anomalies.fetch_add(1, Ordering::Relaxed);
    }
}

/// Directory gauges; `None` in Cluster, where Rivet owns the scheduling state.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DirectorySnapshot {
    pub resident_keys: u64,
    pub retiring: u64,
    pub stop_unconfirmed: u64,
    pub generations: u64,
    pub armed_deadlines: u64,
    pub active_commands: u64,
    pub waiting_commands: u64,
    pub admission_active: u64,
    pub admission_waiting: u64,
}

/// Gauges the maintenance snapshot may read beyond the counters.
///
/// Mini returns its keyed-directory gauges; Cluster returns `None` because the
/// engine owns actor placement and this process has no directory.
pub trait StatsSource: Send + Sync {
    fn directory(&self) -> Option<DirectorySnapshot>;
    fn mode(&self) -> Mode;
}

#[cfg(test)]
#[path = "../observability_test.rs"]
mod tests;
