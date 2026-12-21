//! Host-only MCP operations. Never include proof-bearing payloads in errors or model input.
use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::ports::McpPoolPort;
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) use peri_acp_types::board::CHANNEL;
pub(super) const LEASE: u64 = 120;
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(super) struct Client(pub Arc<dyn McpPoolPort>);

#[derive(Deserialize)]
pub(super) struct Page {
    pub cursor: String,
    pub events: Vec<Value>,
}

pub(super) struct Assignment {
    pub id: String,
    pub epoch: u64,
    pub created_at: String,
    pub revision_reason: Option<String>,
    pub retry_reason: Option<String>,
    pub prompt: String,
    pub needs: Vec<String>,
    pub resource: Option<String>,
    pub read_only: bool,
    pub review: bool,
    pub proof: String,
}

impl Assignment {
    fn parse(value: &Value) -> Result<Self, String> {
        let message = &value["task"];
        let task = &message["task"];
        let part = |field: &Value| {
            field
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "incomplete Board grant".to_owned())
        };
        let until = chrono::DateTime::parse_from_rfc3339(&part(&task["claim"]["until"])?)
            .map_err(|_| "invalid Board deadline")?;
        let actor = part(&task["claim"]["actor"])?;
        if message["channel"] != CHANNEL
            || task["state"] != "claimed"
            || !actor.ends_with("+peri")
            || std::time::SystemTime::from(until)
                <= peri_time::now_wall() + Duration::from_secs(LEASE * 3 / 4)
        {
            return Err("invalid or expiring Board grant".into());
        }
        let id = part(&message["id"])?;
        let created_at = part(&message["createdAt"])?;
        if id.len() > 16
            || !id.bytes().all(|b| b.is_ascii_digit())
            || chrono::DateTime::parse_from_rfc3339(&created_at).is_err()
        {
            return Err("invalid Board task identity".into());
        }
        let needs: Vec<String> = task
            .get("needs")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|_| "invalid Board prerequisites")?
            .unwrap_or_default();
        if needs.len() > 20
            || needs.iter().any(|key| {
                key.is_empty()
                    || key == &id
                    || key.len() > 16
                    || !key.bytes().all(|b| b.is_ascii_digit())
            })
        {
            return Err("invalid Board prerequisites".into());
        }
        Ok(Self {
            needs,
            resource: message["labels"]["resource"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            id,
            created_at,
            revision_reason: task["revisionReason"].as_str().map(str::to_owned),
            retry_reason: task["retryReason"].as_str().map(str::to_owned),
            epoch: task["epoch"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or("missing Board epoch")?,
            prompt: message["text"]
                .as_str()
                .ok_or("missing task text")?
                .to_owned(),
            review: matches!(
                message["labels"]["kind"].as_str(),
                Some("review" | "verification")
            ),
            read_only: matches!(
                message["labels"]["kind"].as_str(),
                Some("review" | "verification" | "investigation" | "research")
            ),
            proof: part(&value["proof"])?,
        })
    }
}

impl Client {
    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
        let raw = peri_time::timeout(CALL_TIMEOUT, self.0.call_board_tool(tool, args))
            .await
            .map_err(|_| format!("{tool} transport timeout"))?
            .map_err(|error| {
                // Do not echo an MCP peer's text: it may include request arguments.
                if let Ok(body) = serde_json::from_str::<Value>(&error) {
                    let code = body["code"]
                        .as_str()
                        .filter(|code| {
                            code.len() <= 48
                                && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                        })
                        .unwrap_or("invalid_error");
                    format!("{tool} rejected: {code}")
                } else if error.contains("claim_lost") {
                    format!("{tool} rejected: claim_lost")
                } else {
                    format!("{tool} transport unavailable")
                }
            })?;
        serde_json::from_str(&raw).map_err(|_| format!("invalid {tool} response"))
    }

    pub async fn cursor(&self) -> Result<String, String> {
        let result = self.call("channels", json!({"limit":1})).await?;
        result["cursor"]
            .as_str()
            .filter(|c| !c.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "missing Board event cursor".into())
    }

    pub async fn events(&self, after: &str) -> Result<Page, String> {
        let value = self
            .call("events", json!({"after":after, "limit":32, "waitMs":3000}))
            .await?;
        let page: Page = serde_json::from_value(value).map_err(|_| "invalid Board events")?;
        if page.cursor.is_empty() || (!page.events.is_empty() && page.cursor == after) {
            return Err("invalid Board cursor progression".into());
        }
        Ok(page)
    }

    pub async fn claim(&self) -> Result<Option<Assignment>, String> {
        let value = self
            .call(
                "task_claim_ready",
                json!({"channel":CHANNEL,"leaseSeconds":LEASE}),
            )
            .await?;
        if value.get("task") == Some(&Value::Null) {
            return Ok(None);
        }
        Assignment::parse(&value).map(Some)
    }

    pub async fn renew(&self, held: &mut Assignment) -> Result<(), String> {
        // Pause the worker while the event loop reconnects. The same proof can
        // resume the lease in a new vb process. Even three timeouts fit within
        // the remaining lease. Never retry a rejected or malformed grant.
        let mut retries = 0;
        let value = loop {
            match self
                .call(
                    "task_renew",
                    json!({"proof":held.proof,"leaseSeconds":LEASE}),
                )
                .await
            {
                Ok(value) => break value,
                Err(error) if error.contains(" transport ") && retries < 2 => {
                    retries += 1;
                    peri_time::sleep(Duration::from_secs(retries)).await;
                }
                Err(error) => return Err(error),
            }
        };
        let next = Assignment::parse(&value)?;
        if held.id != next.id
            || held.epoch != next.epoch
            || held.created_at != next.created_at
            || held.read_only != next.read_only
            || held.review != next.review
            || held.resource != next.resource
            || held.needs != next.needs
        {
            return Err("Board lease identity changed".into());
        }
        held.proof = next.proof;
        Ok(())
    }
}
