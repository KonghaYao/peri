//! User-facing Board projection. Host credentials are injected here, never from ACP params.
use std::collections::HashMap;

use serde_json::{json, Value};

use super::super::SessionState;
use crate::host::workspace::SessionEnvironment;
use crate::transport::types::AcpError;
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
    let text = peri_time::timeout(
        Duration::from_secs(10),
        pool.call_board_tool(name, args.clone()),
    )
    .await
    .map_err(|_| AcpError::new(INTERNAL_ERROR, "board_unavailable"))?
    .map_err(|error| {
        tracing::debug!(%session_id, name, "Board request unsuccessful");
        let (code, detail) = if error.contains("forbidden")
            || error.contains("permission")
            || error.contains("unauthorized")
        {
            (-32003, "board_forbidden")
        } else if error.contains("invalid_cursor") {
            (-32005, "board_stale")
        } else if error.contains("not_found") {
            (-32004, "board_not_found")
        } else {
            (INTERNAL_ERROR, "board_unavailable")
        };
        AcpError::new(code, detail)
    })?;
    project(name, &args, &text)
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
        "board/thread" => &["taskId", "cursor", "limit"],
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
struct Details {
    state: String,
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
    task: Option<Details>,
}

impl Entry {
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

fn project(name: &str, args: &Value, text: &str) -> Result<Value, AcpError> {
    use peri_acp_types::board::{Messages, Task, Tasks};

    let invalid = || AcpError::new(INTERNAL_ERROR, "invalid board response");
    let page = || {
        args["limit"]
            .as_u64()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(invalid)
            .map(|n| n as usize)
    };
    let value = match name {
        "tasks" => {
            #[derive(serde::Deserialize)]
            struct Item {
                message: Entry,
                replies: u64,
            }
            #[derive(serde::Deserialize)]
            struct Listing {
                tasks: Vec<Item>,
            }
            let Listing { tasks } = serde_json::from_str(text).map_err(|_| invalid())?;
            let limit = page()?;
            let more = tasks.len() > limit;
            let tasks = tasks
                .into_iter()
                .take(limit)
                .map(|item| {
                    let entry = item.message;
                    let t = entry.task.ok_or_else(invalid)?;
                    Ok(Task {
                        id: entry.id,
                        text: entry.text,
                        created_at: Some(entry.created_at),
                        state: t.state,
                        actor: t.claim.map(|c| c.actor).or(t.assignee),
                        reason: t.blocked.map(|b| b.reason).or(t.reason),
                        result: t.result,
                        needs: t.needs,
                        replies: item.replies,
                    })
                })
                .collect::<Result<Vec<_>, AcpError>>()?;
            let cursor = tasks.last().filter(|_| more).map(|t| t.id.clone());
            serde_json::to_value(Tasks { tasks, cursor })
        }
        "read" => {
            #[derive(serde::Deserialize)]
            struct Thread {
                message: Entry,
                replies: Vec<Entry>,
            }
            let Thread { message, replies } = serde_json::from_str(text).map_err(|_| invalid())?;
            if args["id"] != message.id {
                return Err(invalid());
            }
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
