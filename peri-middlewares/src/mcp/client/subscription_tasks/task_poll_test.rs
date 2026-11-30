use super::lost_budget_exceeded;
use super::next_poll_delay;
use super::MCP_TASK_LOST_BUDGET;
use super::MCP_TASK_POLL_DEFAULT;
use super::MCP_TASK_POLL_MAX;
use super::MCP_TASK_POLL_MIN;
use std::time::Duration;
use std::time::Instant;

#[test]
fn poll_delay_clamps_and_backs_off() {
    assert_eq!(next_poll_delay(None, 0), MCP_TASK_POLL_DEFAULT);
    assert_eq!(next_poll_delay(Some(0), 0), MCP_TASK_POLL_MIN);
    assert_eq!(next_poll_delay(Some(10), 0), MCP_TASK_POLL_MIN);
    assert_eq!(next_poll_delay(Some(1_000), 0), Duration::from_secs(1));
    assert_eq!(next_poll_delay(Some(60_000), 0), MCP_TASK_POLL_MAX);

    assert_eq!(
        next_poll_delay(Some(1_000), 1),
        Duration::from_secs(2),
        "the first failure doubles the observed interval"
    );
    assert_eq!(
        next_poll_delay(Some(1_000), 5),
        Duration::from_secs(30),
        "backoff caps at MCP_TASK_POLL_ERROR_MAX, not at the server interval"
    );
    assert_eq!(
        next_poll_delay(Some(1_000), u32::MAX),
        Duration::from_secs(30),
        "an absurd error count must not overflow the shift"
    );
    assert_eq!(
        next_poll_delay(Some(1_000), 0),
        Duration::from_secs(1),
        "a successful observation resets the backoff"
    );
}

#[test]
fn lost_budget_is_wall_clock() {
    let since = Instant::now();
    assert!(!lost_budget_exceeded(since, since));
    assert!(!lost_budget_exceeded(
        since,
        since + MCP_TASK_LOST_BUDGET - Duration::from_millis(1)
    ));
    assert!(lost_budget_exceeded(since, since + MCP_TASK_LOST_BUDGET));
    assert!(lost_budget_exceeded(
        since,
        since + MCP_TASK_LOST_BUDGET * 2
    ));
}
