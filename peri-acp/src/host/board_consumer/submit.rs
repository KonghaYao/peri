//! Host-injected Board submission protocol tool.
//!
//! The model supplies only the assignment outcome; identity fields always come
//! from the currently held claim, and the Board package remains the sole
//! authority for lease, epoch, state machine and idempotency validation.

use std::sync::Arc;

use parking_lot::Mutex;
use peri_acp_types::tools::{BaseTool, ToolContext, ToolOutcome, ToolOutput};
use serde_json::{json, Value};

use super::protocol::Client;

pub(super) struct Submission {
    base: Value,
    state: Mutex<State>,
}

enum State {
    Open,
    Settled(Value),
    Closed,
}

impl Submission {
    pub(super) fn new(base: Value) -> Self {
        Self {
            base,
            state: Mutex::new(State::Open),
        }
    }

    pub(super) fn finished(&self) -> bool {
        matches!(*self.state.lock(), State::Settled(_) | State::Closed)
    }
}

pub(super) struct BoardSubmitTool {
    client: Client,
    submission: Arc<Submission>,
}

impl BoardSubmitTool {
    pub(super) fn new(client: Client, submission: Arc<Submission>) -> Self {
        Self { client, submission }
    }

    async fn submit(&self, input: Value) -> ToolOutput {
        {
            let state = self.submission.state.lock();
            match &*state {
                State::Settled(reply) => {
                    return acknowledged(reply.to_string());
                }
                State::Closed => return terminal("closed"),
                State::Open => {}
            }
        }
        if !input.is_object() {
            return failed("BoardSubmit expects a JSON object.");
        }
        let mut receipt = self.submission.base.clone();
        if let Some(status) = input.get("status") {
            receipt["status"] = status.clone();
        }
        if let Some(result) = input.get("result") {
            receipt["result"] = result.clone();
        }
        if let Some(follow_ups) = input.get("followUps") {
            receipt["followUps"] = follow_ups.clone();
        }
        match self.client.call("BoardResult", receipt).await {
            Ok(reply) => {
                *self.submission.state.lock() = State::Settled(reply.clone());
                acknowledged(reply.to_string())
            }
            Err(error) if error.contains("claim_lost") => {
                *self.submission.state.lock() = State::Closed;
                terminal("claim_lost")
            }
            Err(error) if error.contains("conflicting result for this attempt") => {
                *self.submission.state.lock() = State::Closed;
                terminal("already_recorded")
            }
            Err(error) => failed(format!(
                "BoardSubmit failed: {error}. Correct the arguments and retry."
            )),
        }
    }
}

fn acknowledged(text: String) -> ToolOutput {
    ToolOutput::with_outcome(text, ToolOutcome::reported(false))
}

fn terminal(reason: &str) -> ToolOutput {
    ToolOutput::with_outcome(
        json!({"accepted": false, "terminal": true, "reason": reason}).to_string(),
        ToolOutcome::reported(false),
    )
}

fn failed(text: impl Into<String>) -> ToolOutput {
    ToolOutput::with_outcome(text, ToolOutcome::reported(true))
}

#[async_trait::async_trait]
impl BaseTool for BoardSubmitTool {
    fn name(&self) -> &str {
        "BoardSubmit"
    }

    fn description(&self) -> &str {
        "Submit the final result for this Board assignment. The host fills in the current \
         lease's taskId, epoch, claimId and runId, the Board validates lease, epoch and \
         idempotency before settling, and a successful submission ends this run. Results \
         of any length are accepted and stored in full without truncation on the task and \
         thread; the owning Coordinator can page long results with BoardStatus view=result."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["status", "result"],
            "properties": {
                "status": {
                    "type": "string",
                    "enum": ["completed", "blocked", "failed"]
                },
                "result": {
                    "type": "string",
                    "description": "Concrete evidence. Put the key finding first. The full result and reason are stored without truncation; BoardStatus view=result pages long results for reading."
                },
                "followUps": {
                    "type": "array",
                    "maxItems": 4,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["text", "target"],
                        "properties": {
                            "text": {"type": "string"},
                            "target": {"type": "string", "enum": ["self", "contractor"]}
                        }
                    }
                }
            }
        })
    }

    fn is_direct(&self) -> bool {
        true
    }

    async fn invoke(
        &self,
        input: Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let output = self.submit(input).await;
        if output.is_error() == Some(true) {
            return Err(output.text.into());
        }
        Ok(output.text)
    }

    async fn invoke_output(
        &self,
        input: Value,
        _ctx: ToolContext<'_>,
    ) -> Result<ToolOutput, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.submit(input).await)
    }
}
