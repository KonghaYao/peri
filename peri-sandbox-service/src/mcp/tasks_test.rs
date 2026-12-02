use serde_json::json;

use super::*;

fn bash_call(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": "Bash", "arguments": { "command": "sleep 30" } }
    })
}

fn cancel(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": id, "reason": "client disconnected" }
    })
}

#[test]
fn idle_without_observations() {
    let tracker = TaskTracker::new();
    assert!(!tracker.is_busy());
    assert_eq!(tracker.tracked_tasks(), 0);
}

#[test]
fn cancelled_bash_is_uncertain_busy() {
    let tracker = TaskTracker::new();
    tracker.observe(&bash_call(7));
    assert!(!tracker.is_busy());
    tracker.observe(&cancel(7));
    assert!(tracker.is_busy(), "取消后的 Bash 必须按不确定即 busy 处理");
}

#[test]
fn cancelled_non_bash_does_not_pin_idle() {
    let tracker = TaskTracker::new();
    tracker.observe(&json!({
        "jsonrpc": "2.0",
        "id": "read-1",
        "method": "tools/call",
        "params": { "name": "Read", "arguments": {} }
    }));
    tracker.observe(&cancel(7));
    assert!(!tracker.is_busy());

    tracker.observe(&json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": { "name": "Read", "arguments": {} }
    }));
    tracker.observe(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 8 }
    }));
    assert!(
        !tracker.is_busy(),
        "非 Bash 取消不需要 shell_task_list 对账"
    );
}

#[test]
fn cancellation_for_unknown_request_is_ignored() {
    let tracker = TaskTracker::new();
    tracker.observe(&cancel(99));
    assert!(!tracker.is_busy());
}

#[test]
fn probe_interval_is_rate_limited() {
    let tracker = Arc::new(TaskTracker::new());
    assert!(tracker.probe_due());
    tracker.mark_probe();
    assert!(!tracker.probe_due());
}

#[test]
fn observe_does_not_inject_owner_metadata() {
    let tracker = TaskTracker::new();
    let call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "Bash",
            "_meta": { "peri/taskOwner": "owner-a", "peri/threadOwner": "thread-a" }
        }
    });
    tracker.observe(&call);
    // 只读观察不改变消息本身。
    assert_eq!(call["params"]["_meta"]["peri/taskOwner"], "owner-a");
    assert!(!tracker.is_busy());
    let state = lock(&tracker.state);
    let info = state.requests.get("1").expect("请求必须被记账");
    assert_eq!(info.owner.as_deref(), Some("owner-a"));
    assert_eq!(info.thread_owner.as_deref(), Some("thread-a"));
}

#[test]
fn task_results_pin_idle_until_terminal() {
    let tracker = TaskTracker::new();
    tracker.observe_response(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "result": {
            "resultType": "task",
            "task": { "taskId": "workspace:task:1", "status": "working" }
        }
    }));
    assert!(tracker.is_busy());
    assert_eq!(tracker.tracked_tasks(), 1);

    tracker.observe(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/tasks",
        "params": { "task": { "taskId": "workspace:task:1", "status": "completed" } }
    }));
    assert!(!tracker.is_busy());
    assert_eq!(tracker.tracked_tasks(), 0);
}

#[test]
fn tasks_get_results_track_and_finish() {
    let tracker = TaskTracker::new();
    tracker.observe_response(&json!({
        "jsonrpc": "2.0",
        "id": 4,
        "result": { "taskId": "t-1", "status": "working" }
    }));
    assert!(tracker.is_busy());
    tracker.observe_response(&json!({
        "jsonrpc": "2.0",
        "id": 5,
        "result": { "taskId": "t-1", "status": "failed" }
    }));
    assert!(!tracker.is_busy());
}
