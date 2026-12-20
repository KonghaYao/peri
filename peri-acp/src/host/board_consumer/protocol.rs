//! Consumer-only Board wire protocol. No row, runtime pointer or lease secret
//! crosses this boundary. Unknown payloads fail closed before launching work.

use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::builtin_mcp::BOARD_CONSUMER_META_KEY;
use peri_acp_types::ports::{McpPoolPort, McpResourceSubscription};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) const CHANGES: &str = "board://changes";
pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone)]
pub(super) struct Client {
    pub pool: Arc<dyn McpPoolPort>,
    pub token: String,
}

#[derive(Deserialize)]
pub(super) struct Page {
    pub active: bool,
    pub tasks: Vec<Candidate>,
    pub leases: Vec<Lease>,
    pub deliveries: Vec<Delivery>,
}

#[derive(Deserialize)]
pub(super) struct Candidate {
    pub id: String,
    pub actor: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Lease {
    pub task_id: String,
    pub epoch: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Delivery {
    pub id: String,
    pub text: String,
    pub actor: Option<String>,
    pub task_id: Option<String>,
}

impl Delivery {
    pub fn employee(&self) -> Option<&str> {
        self.actor.as_deref().filter(|name| *name != "coordinator")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Assignment {
    pub task_id: String,
    pub epoch: u64,
    pub actor: String,
    pub prompt: String,
    pub kind: String,
    pub employment: String,
    #[serde(default)]
    pub can_delegate: bool,
    pub lease_seconds: u64,
    pub model: Option<String>,
    pub agent: Option<String>,
}

impl Client {
    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
        let raw = tokio::time::timeout(
            CALL_TIMEOUT,
            self.pool.call_instance_tool(
                "board",
                tool,
                args,
                Some(json!({ BOARD_CONSUMER_META_KEY: self.token })),
            ),
        )
        .await
        .map_err(|_| format!("{tool} timed out"))??;
        let result: Value =
            serde_json::from_str(&raw).map_err(|err| format!("invalid {tool} response: {err}"))?;
        if result.get("accepted") == Some(&Value::Bool(false)) {
            return Err(format!("{tool} not accepted"));
        }
        Ok(result)
    }

    /// Subscribe to `board://changes`. Observers stop here: they never perform
    /// a baseline or periodic `BoardPoll` while they do not own wake ownership.
    pub async fn subscribe(&self) -> Result<McpResourceSubscription, String> {
        self.pool
            .subscribe_instance_resource("board", CHANGES)
            .await
    }

    /// Owner (and explicit legacy fallback) handshake: subscribe first, then
    /// take the baseline snapshot before interpreting change signals.
    /// `board://changes` signals local writes and other-process commits (the
    /// board crate polls `PRAGMA data_version`); every signal wakes a fresh
    /// `BoardPoll`, and the runner's 5s RESCAN bounds missed signals.
    pub async fn connect(&self) -> Result<(McpResourceSubscription, Page), String> {
        let stream = self.subscribe().await?;
        let page = self.poll().await?;
        Ok((stream, page))
    }

    pub async fn poll(&self) -> Result<Page, String> {
        serde_json::from_value(self.call("BoardPoll", json!({})).await?)
            .map_err(|err| format!("invalid BoardPoll response: {err}"))
    }

    pub async fn claim(&self, task_id: &str, claim_id: &str) -> Result<Option<Assignment>, String> {
        let args = json!({"taskId": task_id, "claimId": claim_id});
        // A dropped reply can leave a committed lease. Resume the very same
        // grant once, never replace the original id with a fresh intent.
        let value = match self.call("BoardClaim", args.clone()).await {
            Ok(value) => value,
            Err(error) if error.contains("claim_lost") => return Ok(None),
            Err(_) => self.call("BoardClaim", args).await?,
        };
        if value.is_null() {
            return Ok(None);
        }
        let claim: Assignment = serde_json::from_value(value)
            .map_err(|err| format!("invalid BoardClaim response: {err}"))?;
        if claim.task_id != task_id
            || claim.epoch == 0
            || !(30..=3600).contains(&claim.lease_seconds)
            || claim.prompt.trim().is_empty()
            || claim.actor.trim().is_empty()
            || !matches!(claim.employment.as_str(), "employee" | "contractor")
        {
            return Err("invalid Board execution grant".into());
        }
        Ok(Some(claim))
    }
}
