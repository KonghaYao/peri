//! Expose only the child's own public text. The session-store history page
//! excludes the frozen ancestor prefix on both PostgreSQL and SQLite.

use peri_acp_types::compact_reminder::legacy_compact_reminders;
use peri_acp_types::messages::{strip_system_reminders, BaseMessage};
use peri_acp_types::session_resources::{SessionResourceError, SessionResources};
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::thread::{AgentStatus, ThreadMeta};

use super::children_from;
use crate::domain::{ErrorCode, ErrorKind, SwarmError, TurnStatus};
use crate::service::subagents::{unknown_subagent, ChildMessage, SubagentHistory};

const PAGE_ROWS: usize = 100;
const MAX_PAGES: usize = 20;
const MAX_BYTES: usize = 8 * 1024 * 1024;

pub(crate) async fn history_from(
    resources: &dyn SessionResources,
    logical_id: &str,
    root_thread_id: &str,
    subagent_id: &str,
) -> Result<SubagentHistory, SwarmError> {
    // Never use a path parameter directly as a session-store authority.
    let child = children_from(resources, root_thread_id)
        .await?
        .into_iter()
        .find(|meta| meta.id == subagent_id)
        .ok_or_else(|| unknown_subagent(logical_id, subagent_id))?;
    let messages = own_messages(resources, &child).await?;
    // A resume or a concurrent terminal transition must not make the new
    // thread status stand in for a different turn.
    let current = resources
        .load_session_meta(&child.id)
        .await
        .map_err(read_error)?;
    if current.created_at != child.created_at
        || current.parent_thread_id != child.parent_thread_id
        || current.agent_status != child.agent_status
        || current.updated_at != child.updated_at
        || current.message_count != child.message_count
    {
        return Err(SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::SessionConflict,
            "subagent history changed during the read; retry the request",
        ));
    }
    let status = match child.agent_status {
        AgentStatus::Active => TurnStatus::InProgress,
        AgentStatus::Done => TurnStatus::Completed,
        AgentStatus::Cancelled => TurnStatus::Cancelled,
        AgentStatus::Error => TurnStatus::Failed,
    };
    SubagentHistory::project(
        logical_id,
        &child.id,
        child.created_at.timestamp(),
        status,
        child
            .agent_status
            .is_terminal()
            .then(|| child.updated_at.timestamp()),
        messages,
    )
}

async fn own_messages(
    resources: &dyn SessionResources,
    child: &ThreadMeta,
) -> Result<Vec<ChildMessage>, SwarmError> {
    let mut messages = Vec::new();
    let mut cursor = None;
    let mut remaining = MAX_BYTES;
    for _ in 0..MAX_PAGES {
        let page = resources
            .load_history_page(&child.id, cursor.as_ref(), PAGE_ROWS, remaining)
            .await
            .map_err(read_error)?;
        remaining = remaining
            .checked_sub(page.total_bytes())
            .ok_or_else(SwarmError::items_scan_limit)?;
        // Canonical compact records can have the same role as a real prompt.
        // Read only this page's flags, keeping ordinary archived messages.
        let ids: Vec<_> = page.items.iter().map(|entry| entry.id).collect();
        let flags = resources
            .load_message_flags(&child.id, &ids)
            .await
            .map_err(read_error)?;
        // Each page is chronological, while pages move towards older rows.
        messages.extend(
            page.items
                .into_iter()
                .rev()
                .filter(|entry| {
                    !flags.get(&entry.id).is_some_and(|flags| {
                        flags.is_recovery_only()
                            || flags
                                .projection
                                .as_ref()
                                .is_some_and(|projection| projection.recovery_memory.is_some())
                    })
                })
                .filter_map(|entry| public_message(entry.payload)),
        );
        let Some(next) = page.next_cursor else {
            messages.reverse();
            return Ok(messages);
        };
        if remaining == 0 || cursor.as_ref() == Some(&next) {
            break;
        }
        cursor = Some(next);
    }
    Err(SwarmError::items_scan_limit())
}

fn read_error(error: SessionResourceError) -> SwarmError {
    tracing::warn!(error = %error, "subagent history read failed");
    SwarmError::upstream_unavailable("subagent_history").with_source(error)
}

fn public_message(payload: PersistedPayload) -> Option<ChildMessage> {
    let message = payload.as_message()?;
    let id = message.id().as_uuid();
    match message {
        BaseMessage::Human { content, .. } => {
            if !legacy_compact_reminders(message).is_empty() {
                return None;
            }
            let text = strip_system_reminders(&content.text_content());
            let text = prompt_body(&text)?;
            Some(ChildMessage::Prompt {
                id: id.to_string(),
                started_at: id
                    .get_timestamp()
                    .and_then(|ts| i64::try_from(ts.to_unix().0).ok()),
                text: text.to_owned(),
            })
        }
        BaseMessage::Ai { content, .. } => Some(ChildMessage::Assistant {
            id: id.to_string(),
            text: content.text_content(),
            has_tools: message.has_tool_calls(),
        }),
        BaseMessage::System { .. } | BaseMessage::Tool { .. } => None,
    }
}

// A fork's initial Human payload also contains an internal instruction prefix.
fn prompt_body(text: &str) -> Option<&str> {
    // Legacy hard memory predates the structured recovery_memory flag.
    if text.starts_with("[Harness hard memory:") {
        return None;
    }
    let body = if let Some(fork) = text.strip_prefix("<fork_directive>\n") {
        fork.split_once("</fork_directive>\n\n")?.1
    } else if let Some(fork) = text.strip_prefix("<bg_fork_directive>\n") {
        fork.split_once("</bg_fork_directive>\n\n")?.1
    } else {
        text
    };
    (!body.trim().is_empty() && !body.starts_with("<prediction_directive>")).then_some(body)
}
