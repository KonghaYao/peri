//! `notifications/tasks` classification: ids, dedupe, terminal fast path.

use rmcp::model::DetailedTask;
use rmcp::model::ErrorData;
use rmcp::model::InputRequests;
use rmcp::model::Task;
use rmcp::model::TaskPayload;
use rmcp::model::TaskStatus;
use rmcp::model::TaskStatusNotificationParams;
use rmcp::ServiceError;

use super::classify;
use super::classify_open_error;
use super::coalesce;
use super::NotifyDecision;
use super::NotifyOpen;

fn snapshot(task_id: &str, status: TaskStatus, updated: &str) -> DetailedTask {
    let payload = match status {
        TaskStatus::Working => TaskPayload::Working,
        TaskStatus::InputRequired => TaskPayload::InputRequired {
            input_requests: InputRequests::new(),
        },
        TaskStatus::Completed => TaskPayload::Completed {
            result: serde_json::Map::new(),
        },
        TaskStatus::Failed => TaskPayload::Failed {
            error: serde_json::Map::new(),
        },
        TaskStatus::Cancelled => TaskPayload::Cancelled,
        _ => unreachable!("test helper covers every known status"),
    };
    DetailedTask::new(
        Task::new(task_id, status, "2026-01-01T00:00:00Z", updated),
        payload,
    )
}

fn params(task: DetailedTask) -> TaskStatusNotificationParams {
    TaskStatusNotificationParams::new(task)
}

#[test]
fn unrelated_task_id_is_ignored() {
    let mut last = None;
    let decision = classify(
        &params(snapshot("other", TaskStatus::Completed, "t1")),
        "task-1",
        false,
        false,
        &mut last,
    );
    assert!(matches!(decision, NotifyDecision::Ignore));
    assert_eq!(last, None);
}

#[test]
fn duplicate_snapshot_is_ignored() {
    let mut last = None;
    let working = params(snapshot("task-1", TaskStatus::Working, "t1"));
    assert!(matches!(
        classify(&working, "task-1", false, false, &mut last),
        NotifyDecision::PollNow
    ));
    assert!(matches!(
        classify(&working, "task-1", false, false, &mut last),
        NotifyDecision::Ignore
    ));
}

#[test]
fn updated_snapshot_wakes_the_poll_again() {
    let mut last = None;
    let first = params(snapshot("task-1", TaskStatus::Working, "t1"));
    let second = params(snapshot("task-1", TaskStatus::Working, "t2"));
    assert!(matches!(
        classify(&first, "task-1", false, false, &mut last),
        NotifyDecision::PollNow
    ));
    assert!(matches!(
        classify(&second, "task-1", false, false, &mut last),
        NotifyDecision::PollNow
    ));
}

#[test]
fn status_change_at_the_same_timestamp_wakes_the_poll() {
    let mut last = None;
    assert!(matches!(
        classify(
            &params(snapshot("task-1", TaskStatus::Working, "t1")),
            "task-1",
            false,
            false,
            &mut last,
        ),
        NotifyDecision::PollNow
    ));
    assert!(matches!(
        classify(
            &params(snapshot("task-1", TaskStatus::Cancelled, "t1")),
            "task-1",
            false,
            false,
            &mut last,
        ),
        NotifyDecision::Terminal(_)
    ));
}

#[test]
fn input_required_notification_wakes_the_poll() {
    let mut last = None;
    assert!(matches!(
        classify(
            &params(snapshot("task-1", TaskStatus::InputRequired, "t1")),
            "task-1",
            false,
            false,
            &mut last,
        ),
        NotifyDecision::PollNow
    ));
}

#[test]
fn terminal_notification_is_delivered_without_a_second_read() {
    let mut last = None;
    match classify(
        &params(snapshot("task-1", TaskStatus::Completed, "t1")),
        "task-1",
        false,
        false,
        &mut last,
    ) {
        NotifyDecision::Terminal(task) => {
            assert_eq!(task.task.task_id, "task-1");
            assert_eq!(task.status(), TaskStatus::Completed);
        }
        _ => panic!("terminal snapshot must be delivered directly"),
    }
}

#[test]
fn monitor_terminal_notification_still_reads_the_task() {
    let mut last = None;
    let decision = classify(
        &params(snapshot("task-1", TaskStatus::Completed, "t1")),
        "task-1",
        true,
        false,
        &mut last,
    );
    assert!(matches!(decision, NotifyDecision::PollNow));
}

#[test]
fn terminal_notification_after_known_terminal_state_just_polls() {
    let mut last = None;
    let decision = classify(
        &params(snapshot("task-1", TaskStatus::Completed, "t1")),
        "task-1",
        false,
        true,
        &mut last,
    );
    assert!(matches!(decision, NotifyDecision::PollNow));
}

#[test]
fn listen_timeouts_stay_retryable() {
    assert!(matches!(
        classify_open_error(ServiceError::Timeout {
            timeout: std::time::Duration::from_secs(5),
        }),
        NotifyOpen::Unavailable(_)
    ));
    assert!(matches!(
        classify_open_error(ServiceError::TransportClosed),
        NotifyOpen::Unavailable(_)
    ));
    // An explicit protocol answer is definitive: polling only, no retries.
    assert!(matches!(
        classify_open_error(ServiceError::McpError(ErrorData::invalid_request(
            "no tasks capability",
            None
        ))),
        NotifyOpen::Rejected(_)
    ));
}

#[test]
fn notification_reads_coalesce_behind_status_backoff() {
    assert!(matches!(
        coalesce(NotifyDecision::PollNow, 1),
        NotifyDecision::Ignore
    ));
    assert!(matches!(
        coalesce(NotifyDecision::PollNow, 0),
        NotifyDecision::PollNow
    ));
    assert!(matches!(
        coalesce(
            NotifyDecision::Terminal(Box::new(snapshot("task-1", TaskStatus::Completed, "t1"))),
            3,
        ),
        NotifyDecision::Terminal(_)
    ));
}
