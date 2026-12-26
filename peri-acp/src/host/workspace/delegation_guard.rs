//! A scheduled prompt or workflow may still dispatch when the visible agent
//! looks idle. Query its owner over MCP while the host holds switch admission.
use super::SessionEnvironment;
use peri_acp_types::ports::McpPoolPort;
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

#[derive(Deserialize)]
struct Background {
    snapshot: Snapshot,
    completions: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Snapshot {
    tasks: Vec<serde::de::IgnoredAny>,
}

fn no_entries(json: &str, key: &str) -> bool {
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|v| v.get(key)?.as_array().map(Vec::is_empty))
        .unwrap_or(false)
}

fn no_workflows(json: &str) -> bool {
    serde_json::from_str::<Background>(json)
        .is_ok_and(|page| page.snapshot.tasks.is_empty() && page.completions.is_empty())
}

impl SessionEnvironment {
    /// A lazy bridge has no dispatched work. Once created, an absent epoch
    /// means a firing has been handed off but has not finished.
    fn cron_epoch(&self) -> Option<Option<u64>> {
        let session = self.cfg.session_manager.get_session(&self.session_id)?;
        match session.cron_bridge.as_ref() {
            None => Some(None),
            Some(bridge) => bridge.idle_epoch().map(Some),
        }
    }

    pub(crate) async fn workspace_delegations_idle(&self) -> bool {
        let Some(pool) = self.cfg.mcp_pool.as_deref() else {
            return false;
        };
        peri_time::timeout(Duration::from_secs(5), self.delegations_idle(pool))
            .await
            .is_ok_and(|result| result.unwrap_or(false))
    }

    async fn delegations_idle(&self, pool: &dyn McpPoolPort) -> Result<bool, String> {
        if self.cfg.cron_scheduler.is_some() {
            let Some(before) = self.cron_epoch() else {
                return Ok(false);
            };
            // Paused schedules can be re-enabled. Removing a schedule does
            // not acknowledge a trigger already in its outbox.
            if !no_entries(
                &pool.read_instance_resource("cron", "cron://jobs").await?,
                "jobs",
            ) || !no_entries(
                &pool
                    .read_instance_resource("cron", "cron://triggers")
                    .await?,
                "triggers",
            ) || self.cron_epoch() != Some(before)
            {
                return Ok(false);
            }
        }
        let workflow = self.workflow_projection.lock().is_some() || pool.has_instance("workflow");
        if workflow
            && (!no_workflows(
                &pool
                    .read_instance_resource("workflow", "workflow://background-tasks")
                    .await?,
            ) || !no_entries(
                &pool
                    .read_instance_resource("workflow", "workflow://tasks?limit=1")
                    .await?,
                "activeTasks",
            ))
        {
            return Ok(false);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_and_settling_work_cannot_follow_a_switch() {
        assert!(no_entries(r#"{"jobs":[]}"#, "jobs"));
        assert!(!no_entries(r#"{"jobs":[{"enabled":false}]}"#, "jobs"));
        assert!(!no_entries(r#"{"triggers":[{}]}"#, "triggers"));
        assert!(!no_entries(r#"{"entries":[]}"#, "activeTasks"));
        assert!(!no_entries(
            r#"{"activeTasks":[],"triggers":null}"#,
            "triggers"
        ));
        assert!(no_workflows(
            r#"{"snapshot":{"tasks":[]},"completions":[]}"#
        ));
        assert!(!no_workflows(
            r#"{"snapshot":{"tasks":[{}]},"completions":[]}"#
        ));
        assert!(!no_workflows(
            r#"{"snapshot":{"tasks":[]},"completions":[{}]}"#
        ));
        assert!(!no_workflows(r#"{"snapshot":null,"completions":[]}"#));
    }
}
