//! Each claim authorizes one Agent execution. Retries submit the same outcome;
//! they never call the model again to reconstruct a lost acknowledgement.

use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::tools::BaseTool;
use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult};
use peri_agent::session::async_router::AsyncRouter;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::protocol::{Assignment, Client, Delivery};
use super::submit::{BoardSubmitTool, Submission};
use crate::host::task_consumer::jobs::select_cancel;
use crate::host::task_consumer::retry::{bounded, RetryPolicy};

#[derive(Clone)]
pub(super) struct Execution {
    pub client: Client,
    pub executor: Arc<dyn AgentExecutor>,
    pub router: AsyncRouter,
    pub shutdown: CancellationToken,
}

pub(super) fn read_only(kind: &str) -> bool {
    peri_mcp_board::is_read_only_kind(kind)
}

fn read_only_tools() -> Vec<String> {
    ["Read", "Glob", "Grep"]
        .into_iter()
        .map(String::from)
        .collect()
}

// Implementation assignments inherit the executor's full subagent tool set
// (including Bash for builds, tests and commits); agent definitions,
// permissions and MetaHarness still apply there. Read-only kinds keep the
// read-only tool face; scheduling no longer depends on kind.
fn allowed_tools(kind: &str) -> Option<Vec<String>> {
    read_only(kind).then(read_only_tools)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Completed,
    Blocked,
    Failed,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Target {
    #[serde(rename = "self")]
    Employee,
    Contractor,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FollowUp {
    text: String,
    target: Target,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    status: Verdict,
    result: String,
    follow_ups: Option<Vec<FollowUp>>,
}

fn blocked(reason: &str) -> Report {
    Report {
        status: Verdict::Blocked,
        result: reason.to_owned(),
        follow_ups: None,
    }
}

fn renewal_rejected(reply: &Value, receipt: &Value) -> Option<&'static str> {
    match reply.get("active") {
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => return Some("lease inactive"),
        Some(_) => return Some("invalid active field"),
        None => return Some("missing active field"),
    }
    if reply.get("taskId") != receipt.get("taskId") {
        return Some("taskId mismatch");
    }
    if reply.get("epoch") != receipt.get("epoch") {
        return Some("epoch mismatch");
    }
    None
}

const MAX_RESULT_UTF16: usize = 1000;
const FAILURE_RETRY_HINT: &str =
    "Coordinator: check the workspace for uncommitted changes or existing commits before retrying.";

fn truncate_utf16(text: &str, max_units: usize) -> &str {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        let next = used + character.len_utf16();
        if next > max_units {
            return &text[..index];
        }
        used = next;
    }
    text
}

fn failure_evidence(reason: Option<String>, detail: Option<String>) -> String {
    let reason = reason
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let detail = detail
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let summary = match (reason, detail) {
        (Some(reason), Some(detail)) if detail != reason => format!("{reason}: {detail}"),
        (Some(reason), _) => reason,
        (None, Some(detail)) => detail,
        (None, None) => "Agent execution failed".to_owned(),
    };
    // Keep the retry hint visible even when the failure detail is oversized.
    let budget = MAX_RESULT_UTF16.saturating_sub(FAILURE_RETRY_HINT.encode_utf16().count() + 1);
    format!("{}\n{FAILURE_RETRY_HINT}", truncate_utf16(&summary, budget))
}

fn classify(result: AgentRunResult, grant: &Assignment) -> Report {
    let review = matches!(grant.kind.as_str(), "review" | "verification");
    let output = match result {
        AgentRunResult::Ok { output, .. } => output,
        AgentRunResult::Skipped => return blocked("Agent skipped execution. Check prerequisites."),
        AgentRunResult::Dead {
            scope_close_incomplete: true,
            ..
        } => return blocked("Execution cleanup incomplete. Check side effects before retrying."),
        AgentRunResult::Dead {
            reason: Some(reason),
            ..
        } if matches!(reason.as_str(), "execution-blocked" | "interrupted") => {
            return blocked("Agent interrupted or unavailable. Check prerequisites and side effects before retrying.");
        }
        AgentRunResult::Dead { reason, detail, .. } => {
            return Report {
                status: Verdict::Failed,
                result: failure_evidence(reason, detail),
                follow_ups: None,
            };
        }
    };
    let report = match &output {
        Value::String(text) => serde_json::from_str::<Report>(text),
        value => serde_json::from_value::<Report>(value.clone()),
    };
    let mut report = match report {
        Ok(report) => report,
        Err(_) => match output {
            // Plain final text is accepted as completed evidence; malformed
            // structured objects still fail closed.
            Value::String(text) => {
                if text.trim().is_empty() {
                    return Report {
                        status: Verdict::Failed,
                        result: "Agent ended without a result.".into(),
                        follow_ups: None,
                    };
                }
                Report {
                    status: Verdict::Completed,
                    result: text,
                    follow_ups: None,
                }
            }
            _ => {
                return blocked("Agent ended without a structured result. Inspect the assignment.")
            }
        },
    };
    // Validate the trimmed view while preserving the original bytes for BoardResult.
    if report.result.trim().is_empty() || report.result.contains('\0') {
        return blocked("Agent returned invalid or empty evidence. Inspect the assignment.");
    }
    if let Some(follow_ups) = &mut report.follow_ups {
        if !grant.can_delegate
            || grant.employment != "employee"
            || review
            || !matches!(report.status, Verdict::Completed)
            || follow_ups.len() > 4
        {
            return blocked("This assignment did not authorize the requested follow-ups.");
        }
        for item in follow_ups {
            item.text = item.text.trim().to_owned();
            if item.text.is_empty() || item.text.contains('\0') || item.text.chars().count() > 500 {
                return blocked("Follow-up text must contain 1–500 characters.");
            }
        }
    }
    if review && matches!(report.status, Verdict::Completed) {
        let Some(evidence) = report.result.trim_start().strip_prefix("PASS ") else {
            report.status = Verdict::Blocked;
            return report;
        };
        if evidence.trim().is_empty() {
            return blocked("Independent review returned no evidence.");
        }
    }
    report
}

fn assignment_params(grant: &Assignment, run_id: &str) -> AgentRunParams {
    let review = matches!(grant.kind.as_str(), "review" | "verification");
    let mandate = if review {
        "Review independently without edits. Only if every check passes, prefix result with PASS followed by a space and concrete evidence. Otherwise return blocked with the defects."
    } else {
        "Give concrete evidence (artifacts, checks, limitations). Missing inputs or permissions mean blocked. Do not report another task as your own."
    };
    let prompt = format!(
        "Board assignment #{} · {} · {} · {}. Work only on this assignment.\n{}\n\n{}\nWhen finished, call the BoardSubmit tool once with {{\"status\":\"completed\",\"result\":\"evidence\"}}. Allowed status: completed, blocked, failed. You may include followUps. Lead with key evidence. For results over 1000 UTF-16 units, Board shows a summary and stores the full text for the owning Coordinator. BoardSubmit records the result, settles this task, and ends this run. If BoardSubmit is unavailable, output exactly one JSON object with the same structure, no Markdown.",
        grant.task_id, grant.actor, grant.employment, grant.kind, grant.prompt, mandate
    );
    AgentRunParams {
        run_id: run_id.to_owned(),
        agent_id: grant.epoch,
        prompt,
        model: grant.model.clone(),
        agent_type: grant.agent.clone(),
        allowed_tools: allowed_tools(&grant.kind),
        label: Some(format!("Board #{} · {}", grant.task_id, grant.actor)),
        isolation: None,
        phase: None,
        schema: None,
        max_tokens: None,
    }
}

impl Execution {
    pub async fn run(
        &self,
        grant: Assignment,
        claim_id: String,
        stop: CancellationToken,
    ) -> Result<(), String> {
        let run_id = format!("board:{claim_id}");
        let mut receipt = json!({
            "taskId": grant.task_id, "epoch": grant.epoch, "claimId": claim_id,
        });
        if stop.is_cancelled() {
            if self.shutdown.is_cancelled() {
                self.client.call("BoardRelease", receipt).await?;
            }
            return Ok(());
        }
        let params = assignment_params(&grant, &run_id);
        let mut base = receipt.clone();
        base["runId"] = json!(run_id);
        let submission = Arc::new(Submission::new(base));
        let tool = Box::new(BoardSubmitTool::new(
            self.client.clone(),
            Arc::clone(&submission),
        ));
        let report = self
            .execute_held(&grant, &receipt, params, &stop, submission, tool)
            .await;
        self.executor.forget_run(&run_id);
        let Some(report) = report else {
            // A lost lease fences this attempt, even if execution was about to succeed.
            return Ok(());
        };
        receipt["status"] = json!(report.status);
        receipt["result"] = json!(report.result);
        if let Some(follow_ups) = report.follow_ups.filter(|v| !v.is_empty()) {
            receipt["followUps"] = json!(follow_ups);
        }
        receipt["runId"] = json!(run_id);
        self.submit("BoardResult", receipt, &stop).await
    }

    async fn execute_held(
        &self,
        grant: &Assignment,
        receipt: &Value,
        params: AgentRunParams,
        stop: &CancellationToken,
        submission: Arc<Submission>,
        tool: Box<dyn BaseTool>,
    ) -> Option<Report> {
        let period = Duration::from_secs(grant.lease_seconds / 3);
        let execution = self.executor.execute_with_tools(params, vec![tool]);
        tokio::pin!(execution);
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => {
                    if submission.finished() {
                        return None;
                    }
                    // Only shutdown settles a still-held assignment. An epoch
                    // missing from the latest snapshot was already fenced.
                    return self.shutdown.is_cancelled().then(||
                        blocked("Execution interrupted. Check partial changes before resuming.")
                    );
                }
                outcome = &mut execution => {
                    if submission.finished() {
                        return None;
                    }
                    return Some(classify(outcome, grant));
                },
                _ = tokio::time::sleep(period) => {}
            }
            // Failing closed also handles an expired or revoked grant. Do not
            // wait for the old agent to finish before revoking its authority.
            let unconfirmed = match self.client.call("BoardRenew", receipt.clone()).await {
                Ok(reply) => renewal_rejected(&reply, receipt).map(str::to_owned),
                Err(err) if err.contains("claim_lost") => {
                    if submission.finished() {
                        return None;
                    }
                    return None;
                }
                Err(err) => Some(err),
            };
            if let Some(reason) = unconfirmed {
                warn!(error = %reason, task_id = %grant.task_id, "Board lease renewal unconfirmed");
                if submission.finished() {
                    return None;
                }
                return Some(blocked(
                    "Lease renewal unconfirmed. Check partial changes before retrying.",
                ));
            }
        }
    }

    async fn submit(
        &self,
        tool: &str,
        receipt: Value,
        stop: &CancellationToken,
    ) -> Result<(), String> {
        let client = &self.client;
        let receipt_ref = &receipt;
        bounded(
            6,
            RetryPolicy::exponential(Duration::from_millis(200), 2, Duration::from_secs(3)),
            stop,
            move |attempt, error: &String| {
                if error.contains("claim_lost") {
                    return false;
                }
                warn!(tool, attempt, error = %error, "Board receipt not acknowledged");
                true
            },
            move |_attempt| {
                let client = client;
                let receipt = receipt_ref;
                async move { client.call(tool, receipt.clone()).await.map(|_| ()) }
            },
        )
        .await
    }

    pub async fn deliver(&self, item: Delivery, stop: CancellationToken) -> Result<(), String> {
        let mut ack = json!({"id": item.id});
        if let Some(actor) = item.employee() {
            // Answering a historical question requires no new task lease and
            // cannot reopen work or mutate the project.
            let run_id = format!("board:reply:{}", uuid::Uuid::new_v4());
            let params = AgentRunParams {
                run_id: run_id.clone(),
                agent_id: 1,
                prompt: format!(
                    "You are {actor}. Answer this project question read-only. Cite evidence and limitations. Do not execute new work. Return plain text within 1000 UTF-16 units.\n{}",
                    item.text
                ),
                schema: None,
                model: None,
                max_tokens: None,
                agent_type: None,
                isolation: None,
                allowed_tools: Some(read_only_tools()),
                label: Some(format!("Board reply · {actor}")),
                phase: None,
            };
            let reply = select_cancel(&stop, self.executor.execute(params)).await;
            self.executor.forget_run(&run_id);
            match reply {
                Some(AgentRunResult::Ok {
                    output: Value::String(text),
                    ..
                }) if !text.trim().is_empty()
                    && !text.contains('\0')
                    && text.encode_utf16().count() <= 1000 =>
                {
                    ack["reply"] = json!(text);
                }
                None => return Ok(()),
                _ => {
                    let task = item.task_id.as_deref().unwrap_or("unknown");
                    let reason = format!(
                        "{actor} could not answer the question on #{task}. Inspect the thread."
                    );
                    self.router.route_board_delivery(&item.id, &reason).await?;
                    ack["error"] = json!(reason);
                }
            }
        } else {
            self.router
                .route_board_delivery(&item.id, &item.text)
                .await?;
        }
        self.submit("BoardDeliveryAck", ack, &stop).await
    }
}
