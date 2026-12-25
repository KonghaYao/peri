//! Session-scoped execution targets. Never project these paths into the local
//! session directory, which is the owner of the thread and its credentials.
use std::time::Duration;

use peri_acp::transport::types::AcpError;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::AcpTuiClient;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Target {
    pub target_id: String,
    pub transport: String,
    pub host: Option<String>,
    pub root: String,
    pub start_dir: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Proposal {
    pub target_id: String,
    pub request_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Targets {
    pub enabled: bool,
    pub workspace_epoch: u64,
    pub active_target: String,
    pub cwd: String,
    pub targets: Vec<Target>,
    pub proposal: Option<Proposal>,
}

impl Targets {
    pub fn active(&self) -> Option<&Target> {
        self.targets
            .iter()
            .find(|row| row.target_id == self.active_target)
    }

    pub fn is_local(&self) -> bool {
        self.active().is_some_and(|row| row.transport == "local")
            || (!self.enabled && self.active_target == "local" && self.targets.is_empty())
    }

    fn decode(value: Value) -> Result<Self, AcpError> {
        let mut snapshot: Self = serde_json::from_value(value)
            .map_err(|err| AcpError::new(-32603, format!("invalid workspace targets: {err}")))?;
        let mut seen = std::collections::HashSet::new();
        if snapshot.enabled
            && (snapshot.active().is_none()
                || snapshot.cwd.is_empty()
                || snapshot.targets.iter().any(|target| {
                    target.target_id.is_empty() || !seen.insert(target.target_id.as_str())
                })
                || snapshot.proposal.as_ref().is_some_and(|proposal| {
                    proposal.request_id.is_empty() || !seen.contains(proposal.target_id.as_str())
                }))
        {
            return Err(AcpError::new(-32603, "ambiguous workspace targets"));
        }
        snapshot.targets.sort_by(|a, b| {
            (&a.host, &a.transport, &a.target_id).cmp(&(&b.host, &b.transport, &b.target_id))
        });
        Ok(snapshot)
    }
}

impl AcpTuiClient {
    pub(crate) async fn execution_targets(
        &self,
        identity: &(String, u64),
    ) -> Result<Targets, AcpError> {
        let result = self
            .send_session_request(
                identity,
                "_peri/workspace/targets",
                json!({"sessionId":identity.0}),
            )
            .await?;
        Targets::decode(result)
    }

    pub(crate) async fn switch_workspace(
        &self,
        identity: &(String, u64),
        source_epoch: u64,
        target_id: &str,
        switch_id: Uuid,
        proposal: Option<&str>,
    ) -> Result<Targets, AcpError> {
        let mut params = json!({
            "sessionId":identity.0,
            "targetId":target_id,
            "workspaceEpoch":source_epoch,
            "switchId":switch_id.to_string(),
        });
        if let Some(request_id) = proposal {
            params["requestId"] = json!(request_id);
        }
        let result = self
            .send_session_request_with_timeout(
                identity,
                "_peri/workspace/switch",
                params,
                Duration::from_secs(60),
            )
            .await?;
        let snapshot = Targets::decode(result)?;
        if snapshot.active_target != target_id || snapshot.workspace_epoch <= source_epoch {
            return Err(AcpError::new(
                -32603,
                "unexpected workspace acknowledgement",
            ));
        }
        Ok(snapshot)
    }
}

#[cfg(test)]
#[path = "execution_targets_test.rs"]
mod tests;
