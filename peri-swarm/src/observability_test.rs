//! 生命周期计数与快照 schema：平衡、饱和减、字段齐全、顺序稳定、无 canary。

use std::collections::BTreeSet;

use serde_json::Value;

use super::*;
use crate::domain::GapReason;

struct FakeStats {
    directory: Option<DirectorySnapshot>,
    mode: Mode,
}

impl StatsSource for FakeStats {
    fn directory(&self) -> Option<DirectorySnapshot> {
        self.directory
    }

    fn mode(&self) -> Mode {
        self.mode
    }
}

fn mini_stats() -> FakeStats {
    FakeStats {
        directory: Some(DirectorySnapshot {
            resident_keys: 3,
            retiring: 0,
            stop_unconfirmed: 1,
            generations: 7,
            armed_deadlines: 2,
            active_commands: 2,
            waiting_commands: 0,
            admission_active: 1,
            admission_waiting: 0,
        }),
        mode: Mode::Mini,
    }
}

fn limits() -> LimitsSnapshot {
    LimitsSnapshot {
        max_initializing: Some(32),
        max_init_waiters: Some(128),
        channel_capacity: 256,
        max_subscriptions: 32,
        maintenance_trim_secs: 600,
        stats_interval_secs: Some(60),
    }
}

#[test]
fn counters_balance_after_every_start_has_a_finish() {
    let counters = LifecycleCounters::new();
    counters.host_started();
    counters.turn_started();
    counters.init_wait_started();
    counters.managed_task_started();
    counters.subscription_opened();
    counters.commit_started();
    counters.approval_started();
    counters.stop_write_started();
    counters.gap_recorded(GapReason::Deleted);
    counters.lag_recorded(7);
    counters.stop_recorded(StopReason::Idle, StopOutcome::Confirmed);
    counters.stop_recorded(StopReason::Delete, StopOutcome::Unconfirmed);

    counters.host_stopped();
    counters.turn_finished();
    counters.init_wait_finished();
    counters.managed_task_finished();
    counters.subscription_closed();
    counters.commit_finished();
    counters.approval_finished();
    counters.stop_write_finished();

    let snapshot = counters.snapshot();
    assert_eq!(snapshot.live_hosts, 0);
    assert_eq!(snapshot.active_turns, 0);
    assert_eq!(snapshot.waiting_init, 0);
    assert_eq!(snapshot.managed_tasks, 0);
    assert_eq!(snapshot.subscribers, 0);
    assert_eq!(snapshot.commits_active, 0);
    assert_eq!(snapshot.approvals_active, 0);
    assert_eq!(snapshot.stop_writes_active, 0);
    assert_eq!(snapshot.hosts_started_total, 1);
    assert_eq!(snapshot.hosts_stopped_total, 1);
    assert_eq!(snapshot.turns_started_total, 1);
    assert_eq!(snapshot.turns_finished_total, 1);
    assert_eq!(snapshot.init_waits_total, 1);
    assert_eq!(snapshot.managed_tasks_total, 1);
    assert_eq!(snapshot.subscriptions_total, 1);
    assert_eq!(snapshot.commits_total, 1);
    assert_eq!(snapshot.approvals_total, 1);
    assert_eq!(snapshot.stop_writes_total, 1);
    assert_eq!(snapshot.gaps_total(), 1);
    assert_eq!(snapshot.gaps_by_reason[gap_index(GapReason::Deleted)], 1);
    assert_eq!(snapshot.lagged_events_total, 7);
    assert_eq!(snapshot.stops_total(), 2);
    assert_eq!(snapshot.stop_unconfirmed_total(), 1);
    assert_eq!(snapshot.idle_retired_total(), 1);
    assert_eq!(snapshot.anomalies, 0);
}

#[test]
fn a_release_without_a_start_saturates_and_counts_an_anomaly() {
    let counters = LifecycleCounters::new();
    counters.host_stopped();
    counters.turn_finished();
    counters.init_wait_finished();
    counters.managed_task_finished();
    counters.subscription_closed();
    counters.commit_finished();
    counters.approval_finished();
    counters.stop_write_finished();

    let snapshot = counters.snapshot();
    assert_eq!(snapshot.live_hosts, 0, "a gauge never wraps below zero");
    assert_eq!(snapshot.active_turns, 0);
    assert_eq!(snapshot.waiting_init, 0);
    assert_eq!(snapshot.managed_tasks, 0);
    assert_eq!(snapshot.subscribers, 0);
    assert_eq!(snapshot.anomalies, 8, "one anomaly per unbalanced release");
}

#[test]
fn the_snapshot_has_every_key_in_a_stable_order() {
    let counters = LifecycleCounters::new();
    counters.host_started();
    let snapshot = RuntimeSnapshot::collect(
        &mini_stats(),
        &counters.snapshot(),
        Some(PoolSnapshot {
            size: 3,
            idle: 2,
            max: 8,
        }),
        &limits(),
    );
    let json = serde_json::to_string(&snapshot).expect("snapshot serializes");
    let order = [
        "\"report_version\"",
        "\"mode\"",
        "\"scheduling\"",
        "\"work\"",
        "\"streams\"",
        "\"close\"",
        "\"process\"",
        "\"pools\"",
        "\"limits\"",
        "\"features\"",
    ];
    let mut previous = 0;
    for key in order {
        let position = json.find(key).unwrap_or_else(|| panic!("{key} missing"));
        assert!(position > previous, "{key} is out of schema order: {json}");
        previous = position;
    }
    assert!(json.starts_with("{\"report_version\":1,\"mode\":\"mini\","));

    let value: Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(
        object_keys(&value),
        BTreeSet::from([
            "close".to_owned(),
            "features".to_owned(),
            "limits".to_owned(),
            "mode".to_owned(),
            "pools".to_owned(),
            "process".to_owned(),
            "report_version".to_owned(),
            "scheduling".to_owned(),
            "streams".to_owned(),
            "work".to_owned(),
        ])
    );
    assert_eq!(
        object_keys(&value["scheduling"]),
        BTreeSet::from([
            "armed_deadlines".to_owned(),
            "generations".to_owned(),
            "live_hosts".to_owned(),
            "resident_keys".to_owned(),
            "retiring".to_owned(),
            "stop_unconfirmed".to_owned(),
        ])
    );
    assert_eq!(value["scheduling"]["resident_keys"], 3);
    assert_eq!(value["scheduling"]["live_hosts"], 1);
    assert_eq!(value["work"]["active_turns"], 0);
    assert_eq!(value["work"]["active_commands"], 2);
    assert_eq!(value["pools"]["state_store"]["size"], 3);
    assert_eq!(value["pools"]["state_store"]["idle"], 2);
    assert_eq!(value["pools"]["state_store"]["max"], 8);
    assert_eq!(value["pools"]["session_store"], Value::Null);
    assert_eq!(value["limits"]["stats_interval_secs"], 60);
    assert_eq!(value["mode"], "mini");
}

#[test]
fn cluster_reports_nulls_instead_of_directory_zeros() {
    let counters = LifecycleCounters::new();
    let snapshot = RuntimeSnapshot::collect(
        &FakeStats {
            directory: None,
            mode: Mode::Cluster,
        },
        &counters.snapshot(),
        None,
        &limits(),
    );
    let value = serde_json::to_value(&snapshot).expect("snapshot serializes");
    assert_eq!(value["mode"], "cluster");
    for key in [
        "resident_keys",
        "retiring",
        "stop_unconfirmed",
        "generations",
        "armed_deadlines",
    ] {
        assert_eq!(
            value["scheduling"][key],
            Value::Null,
            "{key} must be null, not 0"
        );
    }
    for key in [
        "active_commands",
        "waiting_commands",
        "admission_active",
        "admission_waiting",
    ] {
        assert_eq!(value["work"][key], Value::Null, "{key} must be null, not 0");
    }
    assert_eq!(value["pools"]["state_store"], Value::Null);
    assert_eq!(value["pools"]["session_store"], Value::Null);
    assert_eq!(value["scheduling"]["live_hosts"], 0);
}

#[test]
fn the_snapshot_carries_no_identity_tool_url_or_credential() {
    let counters = LifecycleCounters::new();
    counters.gap_recorded(GapReason::Transport);
    let snapshot = RuntimeSnapshot::collect(&mini_stats(), &counters.snapshot(), None, &limits());
    let json = serde_json::to_string(&snapshot).expect("snapshot serializes");
    // Canaries mirror what must never be selected into the report: a logical
    // id, a root session id, a tool name, an endpoint and a bearer value.
    for canary in [
        "agent-canary",
        "0192f0c5-0000-7000-8000-00000000cafe",
        "canary_tool",
        "https://canary",
        "Bearer canary",
    ] {
        assert!(!json.contains(canary), "snapshot leaked a value: {canary}");
    }
    for key in ["logicalId", "rootSessionId", "tool", "url", "credential"] {
        assert!(
            !json.contains(&format!("\"{key}\"")),
            "snapshot leaked a field: {key}"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn the_process_footprint_is_read_on_supported_targets() {
    let footprint = read_footprint();
    assert!(footprint.rss_bytes.is_some_and(|bytes| bytes > 0));
    assert!(footprint.rss_source.is_some());
    assert!(footprint.fds.is_some());
    assert!(footprint.threads.is_some_and(|threads| threads > 0));
}

fn object_keys(value: &Value) -> BTreeSet<String> {
    value
        .as_object()
        .expect("json object")
        .keys()
        .cloned()
        .collect()
}

#[test]
fn the_snapshot_json_is_byte_stable_across_reads() {
    let counters = LifecycleCounters::new();
    let snapshot = RuntimeSnapshot::collect(&mini_stats(), &counters.snapshot(), None, &limits());
    let first = serde_json::to_string(&snapshot).expect("snapshot serializes");
    let second = serde_json::to_string(&snapshot).expect("snapshot serializes");
    assert_eq!(first, second);
}

#[test]
fn gap_and_stop_labels_are_low_cardinality_spellings() {
    assert_eq!(gap_label(GapReason::Lag), "lag");
    assert_eq!(gap_label(GapReason::Transport), "transport");
    assert_eq!(gap_label(GapReason::HostGone), "host_gone");
    assert_eq!(gap_label(GapReason::Deleted), "deleted");
    assert_eq!(gap_label(GapReason::Capacity), "capacity");
    for reason in StopReason::ALL {
        assert!(!reason.as_str().is_empty());
    }
    assert_eq!(StopOutcome::Confirmed.as_str(), "confirmed");
    assert_eq!(StopOutcome::Unconfirmed.as_str(), "unconfirmed");
}
