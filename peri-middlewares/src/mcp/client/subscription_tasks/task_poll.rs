//! Cadence for observing an external MCP task.
//!
//! SEP-2663 lets the server suggest a polling interval per observation
//! (`pollIntervalMs`). The loop honors it inside fixed bounds so a server can
//! neither spin the connection nor hide a terminal state for minutes. Repeated
//! `tasks/get` failures back off exponentially, and an owner that stays
//! unobservable for [`MCP_TASK_LOST_BUDGET`] wall-clock time is finally treated
//! as lost (the budget replaces the old fixed attempt count, so backoff cannot
//! stretch the wait to hours).

use std::time::Duration;
use std::time::Instant;

/// Lower bound: a server suggesting `0` (or a few milliseconds) must not turn
/// `tasks/get` into a hot loop.
pub(super) const MCP_TASK_POLL_MIN: Duration = Duration::from_millis(250);

/// Default when the server omits `pollIntervalMs`; matches the historical
/// fixed 2-second observation cadence.
pub(super) const MCP_TASK_POLL_DEFAULT: Duration = Duration::from_secs(2);

/// Upper bound for a server-suggested interval. A stale task is still
/// re-observed at least this often.
pub(super) const MCP_TASK_POLL_MAX: Duration = Duration::from_secs(30);

/// Ceiling for the exponential error backoff.
pub(super) const MCP_TASK_POLL_ERROR_MAX: Duration = Duration::from_secs(30);

/// How long an owner may stay unobservable before the loop attempts to settle
/// it as unresolved. This is wall-clock time, not a poll count.
pub(super) const MCP_TASK_LOST_BUDGET: Duration = Duration::from_secs(10 * 60);

/// Delay before the next `tasks/get`.
///
/// `poll_interval_ms` is the last value the server published (`None` before the
/// first observation or when it omits the field); `consecutive_errors` counts
/// failed observations since the last success.
pub(super) fn next_poll_delay(poll_interval_ms: Option<u64>, consecutive_errors: u32) -> Duration {
    let base = poll_interval_ms
        .map(Duration::from_millis)
        .unwrap_or(MCP_TASK_POLL_DEFAULT)
        .clamp(MCP_TASK_POLL_MIN, MCP_TASK_POLL_MAX);
    if consecutive_errors == 0 {
        return base;
    }
    let doublings = consecutive_errors.min(6);
    base.saturating_mul(1 << doublings)
        .min(MCP_TASK_POLL_ERROR_MAX)
}

/// Whether an owner that has been unobservable since `since` consumed the
/// whole lost budget. Callers attempt the unresolved settlement once per
/// observation round after this returns `true`.
pub(super) fn lost_budget_exceeded(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= MCP_TASK_LOST_BUDGET
}

#[cfg(test)]
#[path = "task_poll_test.rs"]
mod tests;
