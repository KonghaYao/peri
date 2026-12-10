//! OTLP gauges mirroring the runtime snapshot (`peri_swarm.runtime.*`).
//!
//! Only built when a meter provider exists; a process without OTLP never
//! constructs one, so the maintenance task records nothing. Labels are limited
//! to low-cardinality enums (`reason`, `outcome`): no session identity, tool
//! name, URL or credential ever becomes an attribute.

use std::sync::Arc;

use opentelemetry::metrics::{Gauge, Meter};
use opentelemetry::KeyValue;

use crate::domain::GapReason;
use crate::observability::{
    gap_index, gap_label, CounterSnapshot, RuntimeSnapshot, StopOutcome, StopReason,
};

/// Every metric name this module exports. All share the `peri_swarm.runtime.`
/// prefix; none carries a per-session dimension.
pub const LIVE_HOSTS_METRIC: &str = "peri_swarm.runtime.scheduling.live_hosts";
pub const RESIDENT_KEYS_METRIC: &str = "peri_swarm.runtime.scheduling.resident_keys";
pub const RETIRING_METRIC: &str = "peri_swarm.runtime.scheduling.retiring";
pub const ARMED_DEADLINES_METRIC: &str = "peri_swarm.runtime.scheduling.armed_deadlines";
pub const ACTIVE_TURNS_METRIC: &str = "peri_swarm.runtime.work.active_turns";
pub const WAITING_INIT_METRIC: &str = "peri_swarm.runtime.work.waiting_init";
pub const MANAGED_TASKS_METRIC: &str = "peri_swarm.runtime.work.managed_tasks";
pub const SUBSCRIBERS_METRIC: &str = "peri_swarm.runtime.streams.subscribers";
pub const LAGGED_EVENTS_METRIC: &str = "peri_swarm.runtime.streams.lagged_events_total";
pub const GAPS_METRIC: &str = "peri_swarm.runtime.streams.gaps";
pub const STOPS_TOTAL_METRIC: &str = "peri_swarm.runtime.close.stops_total";
pub const STOP_UNCONFIRMED_METRIC: &str = "peri_swarm.runtime.close.stop_unconfirmed_total";
pub const IDLE_RETIRED_METRIC: &str = "peri_swarm.runtime.close.idle_retired_total";
pub const STOPS_METRIC: &str = "peri_swarm.runtime.close.stops";
pub const RSS_BYTES_METRIC: &str = "peri_swarm.runtime.process.rss_bytes";
pub const FDS_METRIC: &str = "peri_swarm.runtime.process.fds";
pub const THREADS_METRIC: &str = "peri_swarm.runtime.process.threads";
pub const STATE_POOL_SIZE_METRIC: &str = "peri_swarm.runtime.pools.state_store.size";
pub const STATE_POOL_IDLE_METRIC: &str = "peri_swarm.runtime.pools.state_store.idle";
pub const STATE_POOL_MAX_METRIC: &str = "peri_swarm.runtime.pools.state_store.max";

const GAP_REASONS: [GapReason; 5] = [
    GapReason::Lag,
    GapReason::Transport,
    GapReason::HostGone,
    GapReason::Deleted,
    GapReason::Capacity,
];

/// Recording handles; cloning keeps the same instruments.
#[derive(Clone)]
pub struct RuntimeMetrics {
    inner: Arc<Instruments>,
}

struct Instruments {
    live_hosts: Gauge<u64>,
    resident_keys: Gauge<u64>,
    retiring: Gauge<u64>,
    armed_deadlines: Gauge<u64>,
    active_turns: Gauge<u64>,
    waiting_init: Gauge<u64>,
    managed_tasks: Gauge<u64>,
    subscribers: Gauge<u64>,
    lagged_events: Gauge<u64>,
    gaps: Gauge<u64>,
    stops_total: Gauge<u64>,
    stop_unconfirmed: Gauge<u64>,
    idle_retired: Gauge<u64>,
    stops: Gauge<u64>,
    rss_bytes: Gauge<u64>,
    fds: Gauge<u64>,
    threads: Gauge<u64>,
    state_pool_size: Gauge<u64>,
    state_pool_idle: Gauge<u64>,
    state_pool_max: Gauge<u64>,
}

impl RuntimeMetrics {
    /// Build every gauge once for the process meter.
    pub(crate) fn new(meter: &Meter) -> Self {
        let gauge = |name: &'static str, description: &'static str| {
            meter.u64_gauge(name).with_description(description).build()
        };
        Self {
            inner: Arc::new(Instruments {
                live_hosts: gauge(LIVE_HOSTS_METRIC, "Live ACP hosts in this process"),
                resident_keys: gauge(RESIDENT_KEYS_METRIC, "Keys held by the Mini directory"),
                retiring: gauge(RETIRING_METRIC, "Generations currently closing"),
                armed_deadlines: gauge(ARMED_DEADLINES_METRIC, "Idle deadlines still armed"),
                active_turns: gauge(
                    ACTIVE_TURNS_METRIC,
                    "Turns currently holding a session slot",
                ),
                waiting_init: gauge(
                    WAITING_INIT_METRIC,
                    "Callers waiting on host initialization",
                ),
                managed_tasks: gauge(
                    MANAGED_TASKS_METRIC,
                    "Registered background tasks in flight",
                ),
                subscribers: gauge(SUBSCRIBERS_METRIC, "Active stream receivers"),
                lagged_events: gauge(LAGGED_EVENTS_METRIC, "Events skipped by slow receivers"),
                gaps: gauge(GAPS_METRIC, "Terminal stream gaps by reason"),
                stops_total: gauge(STOPS_TOTAL_METRIC, "Generation stops with a stop proof"),
                stop_unconfirmed: gauge(STOP_UNCONFIRMED_METRIC, "Stops whose proof is incomplete"),
                idle_retired: gauge(IDLE_RETIRED_METRIC, "Confirmed idle retirements"),
                stops: gauge(STOPS_METRIC, "Stops by reason and outcome"),
                rss_bytes: gauge(RSS_BYTES_METRIC, "Process resident set in bytes"),
                fds: gauge(FDS_METRIC, "Open file descriptors"),
                threads: gauge(THREADS_METRIC, "Process threads"),
                state_pool_size: gauge(STATE_POOL_SIZE_METRIC, "State-store pool connections"),
                state_pool_idle: gauge(STATE_POOL_IDLE_METRIC, "Idle state-store connections"),
                state_pool_max: gauge(STATE_POOL_MAX_METRIC, "State-store pool ceiling"),
            }),
        }
    }

    /// Record one snapshot; a `null` snapshot field records nothing.
    pub fn record(&self, snapshot: &RuntimeSnapshot, counters: &CounterSnapshot) {
        let inner = self.inner.as_ref();
        inner.live_hosts.record(snapshot.scheduling.live_hosts, &[]);
        record_optional(&inner.resident_keys, snapshot.scheduling.resident_keys);
        record_optional(&inner.retiring, snapshot.scheduling.retiring);
        record_optional(&inner.armed_deadlines, snapshot.scheduling.armed_deadlines);
        inner.active_turns.record(snapshot.work.active_turns, &[]);
        inner.waiting_init.record(snapshot.work.waiting_init, &[]);
        inner.managed_tasks.record(snapshot.work.managed_tasks, &[]);
        inner.subscribers.record(snapshot.streams.subscribers, &[]);
        inner
            .lagged_events
            .record(snapshot.streams.lagged_events_total, &[]);
        inner.stops_total.record(snapshot.close.stops_total, &[]);
        inner
            .stop_unconfirmed
            .record(snapshot.close.stop_unconfirmed_total, &[]);
        inner
            .idle_retired
            .record(snapshot.close.idle_retired_total, &[]);
        for reason in GAP_REASONS {
            let label = KeyValue::new("reason", gap_label(reason));
            inner
                .gaps
                .record(counters.gaps_by_reason[gap_index(reason)], &[label]);
        }
        for reason in StopReason::ALL {
            let label = KeyValue::new("reason", reason.as_str());
            let counts = counters.stops_by_reason[reason.index()];
            inner.stops.record(
                counts.confirmed,
                &[
                    label.clone(),
                    KeyValue::new("outcome", StopOutcome::Confirmed.as_str()),
                ],
            );
            inner.stops.record(
                counts.unconfirmed,
                &[
                    label,
                    KeyValue::new("outcome", StopOutcome::Unconfirmed.as_str()),
                ],
            );
        }
        record_optional(&inner.rss_bytes, snapshot.process.rss_bytes);
        record_optional(&inner.fds, snapshot.process.fds);
        record_optional(&inner.threads, snapshot.process.threads);
        if let Some(pool) = snapshot.pools.state_store {
            inner.state_pool_size.record(u64::from(pool.size), &[]);
            inner.state_pool_idle.record(u64::from(pool.idle), &[]);
            inner.state_pool_max.record(u64::from(pool.max), &[]);
        }
    }
}

fn record_optional(gauge: &Gauge<u64>, value: Option<u64>) {
    if let Some(value) = value {
        gauge.record(value, &[]);
    }
}
