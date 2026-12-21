//! User-facing Board projection. Host credentials are injected here, never from ACP params.
use std::collections::HashMap;

use serde_json::{json, Value};

use super::super::{board_consumer, SessionState};
use crate::host::workspace::SessionEnvironment;
use crate::transport::types::AcpError;
use peri_acp_types::board::{Activity, ActivityEvent, Counts, Overview, Task, Tasks};
use std::{sync::Arc, time::Duration};

/// ACP error code for methods the session may not use.
const METHOD_NOT_AVAILABLE: i64 = -32601;
/// ACP error code for malformed request parameters.
const INVALID_PARAMS: i64 = -32602;
/// ACP error code for board read failures after admission.
const INTERNAL_ERROR: i64 = -32603;

pub(in crate::host) fn handles(method: &str) -> bool {
    matches!(
        method,
        "board/tasks"
            | "board/thread"
            | "board/inbox"
            | "board/activity"
            | "board/history"
            | "board/reply"
            | "board/reopen"
            | "board/unblock"
    )
}

pub(in crate::host) struct Prepared {
    session_id: String,
    cwd: String,
    environment: Arc<SessionEnvironment>,
}

// Only capture admission facts under the sessions lock. Both workspace
// validation and the external MCP round trip run on the session request task.
pub(in crate::host) fn prepare(
    params: &Value,
    sessions: &HashMap<String, SessionState>,
) -> Result<Prepared, AcpError> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AcpError::new(INVALID_PARAMS, "missing sessionId"))?;
    let session = sessions
        .get(session_id)
        .ok_or_else(|| AcpError::new(INVALID_PARAMS, "session not found"))?;
    if session.closing || session.close_in_flight != 0 {
        return Err(AcpError::new(INVALID_PARAMS, "session is closing"));
    }
    let beta_enabled = session
        .frozen
        .as_ref()
        .is_some_and(crate::session::coordinator_beta_enabled);
    if !beta_enabled {
        return Err(AcpError::new(METHOD_NOT_AVAILABLE, "board_disabled"));
    }
    let environment = session
        .environment
        .as_ref()
        .ok_or_else(|| AcpError::new(INTERNAL_ERROR, "session environment unavailable"))?;
    Ok(Prepared {
        session_id: session_id.to_owned(),
        cwd: session.cwd.clone(),
        environment: Arc::clone(environment),
    })
}

pub(in crate::host) async fn execute(
    method: &str,
    params: &Value,
    prepared: Prepared,
) -> Result<Value, AcpError> {
    let Prepared {
        session_id,
        cwd,
        environment,
    } = prepared;
    let (name, args) = command(method, params)?;
    crate::host::workspace::validate_expected(&environment.cfg, &session_id, Some(&cwd)).await?;
    let pool = environment
        .cfg
        .mcp_pool
        .as_ref()
        .ok_or_else(|| AcpError::new(INTERNAL_ERROR, "session MCP pool unavailable"))?;
    // Local session identifiers are never input parameters. Resolve the visible
    // root through the verified Board connection before opening a cold transcript.
    let (tool, mut wire) = if name == "history" {
        ("read", json!({"id":args["id"],"limit":1}))
    } else if name == "tasks" {
        let mut wire = args.clone();
        wire["overview"] = json!(true);
        (name, wire)
    } else {
        (name, args.clone())
    };
    peri_time::timeout(Duration::from_secs(10), async {
        let text = loop {
            match pool.call_board_tool(tool, wire.clone()).await {
                Ok(text) => break text,
                Err(error) if shrink_page(name, &mut wire, &error) => continue,
                Err(error) => {
                    tracing::debug!(%session_id, name, "Board request unsuccessful");
                    return Err(public_error(&error));
                }
            }
        };
        if name == "history" {
            let (task_id, stamp) = history_target(&args, &text)?;
            let history = board_consumer::history(
                &environment,
                &session_id,
                &task_id,
                &stamp,
                args["cursor"].as_str(),
                args["limit"].as_u64().ok_or_else(invalid_response)? as usize,
            )
            .await
            .map_err(|error| public_error(&error))?;
            return serde_json::to_value(history).map_err(|_| invalid_response());
        }
        let mut projection = project(name, &wire, &text)?;
        if matches!(name, "tasks" | "read") {
            attach_workers(&mut projection, &environment, &session_id).await;
        }
        Ok(projection)
    })
    .await
    .map_err(|_| AcpError::new(INTERNAL_ERROR, "board_unavailable"))?
}

// Large results or replies can exceed vb's stdio budget even on a bounded
// page. Keep the same cursor and one lookahead row for tasks/thread. Only
// replay reads, under the original timeout, on this explicit Board error.
fn shrink_page(name: &str, wire: &mut Value, error: &str) -> bool {
    let min = match name {
        "tasks" | "read" => 2,
        "activity" | "inbox" => 1,
        _ => return false,
    };
    let Some(limit) = wire["limit"].as_u64().filter(|n| *n > min) else {
        return false;
    };
    if !serde_json::from_str::<Value>(error).is_ok_and(|e| e["code"] == "page_too_large") {
        return false;
    }
    wire["limit"] = json!((limit / 2).max(min));
    true
}

fn public_error(error: &str) -> AcpError {
    let (code, detail) = if error.contains("forbidden")
        || error.contains("permission")
        || error.contains("unauthorized")
    {
        (-32003, "board_forbidden")
    } else if error.contains("invalid_cursor") {
        (-32005, "board_stale")
    } else if error.contains("not_found") {
        (-32004, "board_not_found")
    } else if error == "board_upgrade_required" {
        (-32006, "board_upgrade_required")
    } else {
        (INTERNAL_ERROR, "board_unavailable")
    };
    AcpError::new(code, detail)
}

fn invalid_response() -> AcpError {
    AcpError::new(INTERNAL_ERROR, "invalid board response")
}

fn history_target(args: &Value, text: &str) -> Result<(String, String), AcpError> {
    let result: Value = serde_json::from_str(text).map_err(|_| invalid_response())?;
    let message = &result["message"];
    if message["id"] != args["id"]
        || message["channel"] != peri_acp_types::board::CHANNEL
        || message["deleted"] == true
        || !message["task"].is_object()
    {
        return Err(AcpError::new(-32004, "board_not_found"));
    }
    Ok((
        message["id"]
            .as_str()
            .ok_or_else(invalid_response)?
            .to_owned(),
        message["createdAt"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(invalid_response)?
            .to_owned(),
    ))
}

async fn attach_workers(data: &mut Value, environment: &SessionEnvironment, session_id: &str) {
    // The global attention list can overlap the selected task page. Resolve
    // each binding once so an in-flight progress update cannot split the view.
    let mut seen = HashMap::new();
    for path in ["/tasks", "/overview/attention", "/task"] {
        let Some(section) = data.pointer_mut(path) else {
            continue;
        };
        let tasks = match section {
            Value::Array(items) => items.as_mut_slice(),
            Value::Object(_) => std::slice::from_mut(section),
            _ => continue,
        };
        for task in tasks {
            let (Some(id), Some(stamp)) = (task["id"].as_str(), task["createdAt"].as_str()) else {
                continue;
            };
            let key = (id.to_owned(), stamp.to_owned());
            let resolved = match seen.entry(key) {
                std::collections::hash_map::Entry::Occupied(existing) => existing.into_mut(),
                std::collections::hash_map::Entry::Vacant(missing) => {
                    let worker =
                        board_consumer::worker_view(environment, session_id, id, stamp).await;
                    missing.insert(worker)
                }
            };
            if let Some(mut worker) = resolved.clone() {
                if task["state"] != "claimed" || task["epoch"] != worker.attempt {
                    worker.active = false;
                    worker.activity = None;
                }
                task["worker"] = json!(worker);
            }
        }
    }
}

fn command(method: &str, params: &Value) -> Result<(&'static str, Value), AcpError> {
    let invalid = || AcpError::new(INVALID_PARAMS, "invalid board request");
    let fields = params.as_object().ok_or_else(invalid)?;
    let require = |key: &str, max: usize| {
        params[key]
            .as_str()
            .filter(|s| {
                !s.trim().is_empty() && !s.contains('\0') && s.encode_utf16().count() <= max
            })
            .ok_or_else(invalid)
    };
    let allowed: &[&str] = match method {
        "board/reply" => &["taskId", "requestId", "text"],
        "board/unblock" | "board/reopen" => &["taskId"],
        "board/tasks" => &["state", "cursor", "limit"],
        "board/thread" | "board/history" | "board/activity" => &["taskId", "cursor", "limit"],
        "board/inbox" => &["cursor", "limit"],
        _ => return Err(invalid()),
    };
    if fields
        .keys()
        .any(|k| k != "sessionId" && !allowed.contains(&k.as_str()))
    {
        return Err(invalid());
    }
    let page = || {
        fields
            .get("limit")
            .map_or(Some(32), Value::as_u64)
            .filter(|n| (1..=99).contains(n))
            .ok_or_else(invalid)
    };
    let after = || {
        fields
            .get("cursor")
            .map(|_| require("cursor", 128))
            .transpose()
    };
    let task_id = || {
        let id = require("taskId", 16)?;
        if !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        Ok(id)
    };
    match method {
        "board/reply" => Ok((
            "reply",
            json!({
                "re":task_id()?, "text":require("text", 10_000)?, "id":require("requestId", 200)?
            }),
        )),
        "board/unblock" | "board/reopen" => Ok((
            "task_update",
            json!({"id":task_id()?, "action":&method["board/".len()..]}),
        )),
        "board/history" => Ok((
            "history",
            json!({"id":task_id()?,"cursor":after()?,"limit":page()?}),
        )),
        "board/activity" => {
            let mut args = json!({"channel":peri_acp_types::board::CHANNEL,"limit":page()?});
            if fields.contains_key("taskId") {
                args["id"] = json!(task_id()?);
            }
            if let Some(cursor) = after()? {
                args["before"] = json!(cursor);
            }
            Ok(("activity", args))
        }
        "board/inbox" => {
            let mut args = json!({"limit":page()?});
            if let Some(before) = after()? {
                args["before"] = json!(before);
            }
            Ok(("inbox", args))
        }
        // Native cursors can be high-water marks even on the last page. Ask for
        // one extra row and resume after the last *displayed* root or reply.
        "board/tasks" => {
            let state = fields
                .get("state")
                .map(|_| require("state", 16))
                .transpose()?
                .unwrap_or("open");
            if !matches!(
                state,
                "open"
                    | "all"
                    | "claimed"
                    | "ready"
                    | "waiting"
                    | "failed"
                    | "blocked"
                    | "canceled"
                    | "completed"
            ) {
                return Err(invalid());
            }
            let mut args =
                json!({"channel":peri_acp_types::board::CHANNEL,"state":state,"limit":page()? + 1});
            if let Some(cursor) = after()? {
                args["after"] = json!(cursor);
            }
            Ok(("tasks", args))
        }
        "board/thread" => {
            let id = task_id()?;
            Ok((
                "read",
                json!({"id":id, "after":after()?.unwrap_or(id), "limit":page()? + 1}),
            ))
        }
        _ => Err(invalid()),
    }
}

#[derive(serde::Deserialize)]
struct Actor {
    actor: String,
}

#[derive(serde::Deserialize)]
struct Block {
    reason: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Details {
    state: String,
    by: Option<String>,
    #[serde(default)]
    owner: String,
    #[serde(default)]
    epoch: u64,
    revision_reason: Option<String>,
    retry_reason: Option<String>,
    #[serde(rename = "for")]
    assignee: Option<String>,
    claim: Option<Actor>,
    blocked: Option<Block>,
    reason: Option<String>,
    result: Option<String>,
    needs: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    text: String,
    by: Actor,
    created_at: String,
    #[serde(default)]
    labels: HashMap<String, String>,
    channel: Option<String>,
    task: Option<Details>,
}

impl Entry {
    fn take_task(&mut self, replies: u64) -> Option<Task> {
        let t = self.task.take()?;
        let claimant = t.claim.map(|c| c.actor);
        Some(Task {
            verdict: peri_acp_types::board::evidence::verdict(
                self.labels.get("kind").map(String::as_str),
                &t.state,
                t.result.as_deref(),
            )
            .map(str::to_owned),
            id: self.id.clone(),
            text: self.text.clone(),
            created_at: Some(self.created_at.clone()),
            state: t.state,
            creator: t
                .by
                .filter(|by| !by.is_empty())
                .unwrap_or_else(|| self.by.actor.clone()),
            owner: t.owner,
            actor: claimant.clone().or_else(|| t.assignee.clone()),
            claimant,
            assignee: t.assignee,
            kind: self.labels.remove("kind"),
            epoch: t.epoch,
            revision_reason: t.revision_reason,
            worker: None,
            reason: t.blocked.map(|b| b.reason).or(t.reason).or(t.retry_reason),
            result: t.result,
            needs: t.needs,
            replies,
        })
    }
    fn message(self, thread_id: Option<String>) -> peri_acp_types::board::Message {
        peri_acp_types::board::Message {
            id: self.id,
            text: self.text,
            actor: self.by.actor,
            created_at: Some(self.created_at),
            thread_id,
        }
    }
}

#[derive(serde::Deserialize)]
struct Item {
    message: Entry,
    replies: u64,
}

impl Item {
    fn public(mut self) -> Result<Task, AcpError> {
        self.message
            .take_task(self.replies)
            .ok_or_else(invalid_response)
    }
}

fn task_page(text: &str, limit: usize) -> Result<Tasks, AcpError> {
    #[derive(serde::Deserialize)]
    struct Listing {
        tasks: Vec<Item>,
        counts: Option<Counts>,
        attention: Option<Vec<Item>>,
    }
    let listing: Listing = serde_json::from_str(text).map_err(|_| invalid_response())?;
    let more = listing.tasks.len() > limit;
    let tasks = listing
        .tasks
        .into_iter()
        .take(limit)
        .map(Item::public)
        .collect::<Result<Vec<_>, _>>()?;
    let cursor = tasks.last().filter(|_| more).map(|t| t.id.clone());
    let overview = match (listing.counts, listing.attention) {
        (None, None) => None,
        (Some(counts), Some(items)) if items.len() <= 6 => Some(Overview {
            counts,
            attention: items
                .into_iter()
                .map(Item::public)
                .collect::<Result<_, _>>()?,
        }),
        _ => return Err(invalid_response()),
    };
    Ok(Tasks {
        tasks,
        cursor,
        overview,
    })
}

fn activity_page(args: &Value, text: &str) -> Result<Activity, AcpError> {
    #[derive(serde::Deserialize)]
    struct Timeline {
        events: Vec<Event>,
        older: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Event {
        cursor: String,
        #[serde(rename = "type")]
        kind: String,
        by: Option<Actor>,
        at: String,
        payload: Payload,
        message: Option<Snapshot>,
    }
    #[derive(serde::Deserialize)]
    struct Payload {
        id: String,
        thread: Option<String>,
        epoch: Option<u64>,
        reason: Option<String>,
        result: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Snapshot {
        text: String,
        task: Option<Version>,
    }
    #[derive(serde::Deserialize)]
    struct Version {
        epoch: u64,
    }

    let timeline: Timeline = serde_json::from_str(text).map_err(|_| invalid_response())?;
    let mut events = Vec::with_capacity(timeline.events.len());
    for event in timeline.events {
        let p = event.payload;
        let task_id = p.thread.unwrap_or(p.id);
        if args["id"].as_str().is_some_and(|id| id != task_id) {
            return Err(invalid_response());
        }
        let epoch = p
            .epoch
            .or_else(|| event.message.as_ref()?.task.as_ref().map(|t| t.epoch));
        let text = p
            .reason
            .or(p.result)
            .or_else(|| event.message.map(|m| m.text))
            .unwrap_or_default();
        events.push(ActivityEvent {
            id: event.cursor,
            task_id,
            kind: event.kind,
            epoch,
            actor: event.by.map(|by| by.actor),
            text,
            created_at: event.at,
        });
    }
    Ok(Activity {
        events,
        cursor: timeline.older,
    })
}

fn project(name: &str, args: &Value, text: &str) -> Result<Value, AcpError> {
    use peri_acp_types::board::Messages;

    let invalid = || AcpError::new(INTERNAL_ERROR, "invalid board response");
    let page = || {
        args["limit"]
            .as_u64()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(invalid)
            .map(|n| n as usize)
    };
    let value = match name {
        "tasks" => serde_json::to_value(task_page(text, page()?)?),
        "activity" => serde_json::to_value(activity_page(args, text)?),
        "read" => {
            #[derive(serde::Deserialize)]
            struct Thread {
                message: Entry,
                replies: Vec<Entry>,
            }
            let Thread {
                mut message,
                replies,
            } = serde_json::from_str(text).map_err(|_| invalid())?;
            if args["id"] != message.id {
                return Err(invalid());
            }
            let task = if message.channel.as_deref() == Some(peri_acp_types::board::CHANNEL) {
                message.take_task(0)
            } else {
                None
            };
            let limit = page()?;
            let more = replies.len() > limit;
            let mut messages = Vec::with_capacity(limit + 1);
            if args["after"] == message.id {
                messages.push(message.message(None));
            }
            messages.extend(replies.into_iter().take(limit).map(|r| r.message(None)));
            let cursor = messages.last().filter(|_| more).map(|m| m.id.clone());
            serde_json::to_value(Messages {
                messages,
                cursor,
                task,
                unread: None,
            })
        }
        "inbox" => {
            #[derive(serde::Deserialize)]
            struct Item {
                thread: String,
                last: Entry,
            }
            #[derive(serde::Deserialize)]
            struct Inbox {
                items: Vec<Item>,
                unread: u64,
                older: Option<String>,
            }
            let inbox: Inbox = serde_json::from_str(text).map_err(|_| invalid())?;
            let messages = inbox
                .items
                .into_iter()
                .map(|i| i.last.message(Some(i.thread)))
                .collect();
            serde_json::to_value(Messages {
                messages,
                cursor: inbox.older,
                task: None,
                unread: Some(inbox.unread),
            })
        }
        "reply" | "task_update" => {
            let data: Value = serde_json::from_str(text).map_err(|_| invalid())?;
            let accepted = if name == "reply" {
                data["message"]["re"] == args["re"] && data["message"]["id"].is_string()
            } else {
                data["task"]["id"] == args["id"] && data["task"]["task"]["state"].is_string()
            };
            if !accepted {
                return Err(invalid());
            }
            return Ok(json!({"accepted":true}));
        }
        _ => return Err(invalid()),
    };
    value.map_err(|_| invalid())
}

#[cfg(test)]
#[path = "board_test.rs"]
mod tests;
