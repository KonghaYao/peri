//! Host-confirmed background work for one session generation.
//!
//! `pendingTasks` on a prompt reply is a snapshot taken when the turn ended; a
//! task may finish long after it. Retirement asks the host for the current set
//! instead of trusting that snapshot (`session/bg-tasks`).

use peri_acp::transport::AcpTransport as _;
use serde_json::{json, Value};

use super::{AcpChild, ChildError};

/// Statuses the host still owns; every other status is settled.
///
/// This mirrors the agent-side `active_count` behind `pendingTasks`, so the
/// probe and the turn reply use one definition of "unsettled".
const UNSETTLED_STATUSES: [&str; 2] = ["running", "completing"];

/// Count unsettled tasks in a `session/bg-tasks` snapshot.
///
/// `unsettled` is the host's tree-wide count and matches what `pendingTasks`
/// reports. Older projections without it fall back to the status filter.
fn unsettled_tasks(snapshot: &Value) -> u32 {
    let retained = u32::from(snapshot["retained"] == true);
    if let Some(unsettled) = snapshot.get("unsettled").and_then(Value::as_u64) {
        return retained.max(u32::try_from(unsettled).unwrap_or(u32::MAX));
    }
    let Some(tasks) = snapshot.get("tasks").and_then(Value::as_array) else {
        return retained;
    };
    let count = tasks
        .iter()
        .filter(|task| {
            task.get("status")
                .and_then(Value::as_str)
                .is_some_and(|status| UNSETTLED_STATUSES.contains(&status))
        })
        .count();
    retained.max(u32::try_from(count).unwrap_or(u32::MAX))
}

impl AcpChild {
    pub(in crate::actor) fn retain_task_host(&self, lease: &std::sync::Arc<dyn Send + Sync>) {
        if let Some(tasks) = self.tasks.as_ref().and_then(std::sync::Weak::upgrade) {
            tasks.retain_task_host(lease);
        }
    }

    /// A transport can outlast the local host. A live owner needs a fresh
    /// retirement check even when the last Turn reported zero tasks.
    pub(crate) async fn owns_host(&self) -> bool {
        self.host.lock().await.is_some()
    }

    /// Cron jobs live in the host across turns and are absent from pendingTasks.
    pub(crate) async fn has_active_cron(&self) -> Result<bool, ChildError> {
        let snapshot = self
            .client
            .send_request(
                "_peri/cron_activity",
                json!({ "sessionId": self.session_id }),
            )
            .await
            .map_err(ChildError::rpc)?;
        snapshot
            .get("active")
            .and_then(Value::as_bool)
            .ok_or_else(|| ChildError::Local("invalid cron activity response".into()))
    }

    /// Ask the owning host how much background work it still holds.
    ///
    /// A failed request is the caller's decision: the last reported snapshot is
    /// not proof that the host is finished.
    pub async fn unsettled_background_tasks(&self) -> Result<u32, ChildError> {
        let snapshot = self
            .client
            .send_request("session/bg-tasks", json!({ "sessionId": self.session_id }))
            .await
            .map_err(ChildError::rpc)?;
        Ok(unsettled_tasks(&snapshot))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn only_running_and_completing_tasks_are_unsettled() {
        let snapshot = json!({
            "tasks": [
                { "task_id": "bg-1", "status": "running" },
                { "task_id": "bg-2", "status": "completing" },
                { "task_id": "bg-3", "status": "completed" },
                { "task_id": "bg-4", "status": "cancelled" },
                { "task_id": "bg-5", "status": "delivery_pending" },
            ],
        });
        assert_eq!(super::unsettled_tasks(&snapshot), 2);
        assert_eq!(super::unsettled_tasks(&json!({ "tasks": [] })), 0);
        assert_eq!(super::unsettled_tasks(&json!({})), 0);
    }

    #[test]
    fn online_obligations_survive_a_zero_task_count() {
        let mut snapshot = json!({"tasks": [], "unsettled": 0, "retained": true});
        assert_eq!(super::unsettled_tasks(&snapshot), 1);
        snapshot["retained"] = json!(false);
        assert_eq!(super::unsettled_tasks(&snapshot), 0);
    }

    /// Child-owned work only appears in the host's tree-wide count.
    #[test]
    fn the_host_tree_count_wins_over_the_flat_task_list() {
        let snapshot = json!({
            "unsettled": 1,
            "tasks": [{ "task_id": "bg-1", "status": "completed" }],
        });
        assert_eq!(super::unsettled_tasks(&snapshot), 1);
    }
}
