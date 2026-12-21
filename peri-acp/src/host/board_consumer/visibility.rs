//! Read-only worker projection. Board owns the claim. A live label only describes
//! this process's execution, never a reason to start or recover a worker.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use chrono::DateTime;
use parking_lot::Mutex;
use peri_acp_types::board::{Message, Messages, Worker};
use peri_acp_types::history_page::HistoryEntryRole;
use peri_acp_types::history_window::{HistoryCommittedTail, HistorySource, HistoryWindowDirection};
use peri_acp_types::messages::{strip_system_reminders, BaseMessage, MessageId};
use peri_acp_types::session_resources::{
    BindingState, HistoryWindowEntry, HistoryWindowPagePlan, SessionResourceError,
    SessionResourceErrorKind,
};
use peri_acp_types::thread::{ThreadId, ThreadMeta};
use peri_time::Instant;
use uuid::Uuid;

use super::continuity::{self, Binding};
use crate::host::workspace::SessionEnvironment;

type Key = (PathBuf, String, u64);
static ACTIVE: LazyLock<Mutex<HashMap<Key, Arc<Live>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Live {
    started: Instant,
    activity: Mutex<String>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

pub(super) struct ActivityGuard {
    key: Key,
    live: Arc<Live>,
}

pub(super) fn register(
    dir: &Path,
    task_id: &str,
    epoch: u64,
    notify: Arc<dyn Fn() + Send + Sync>,
) -> ActivityGuard {
    let key = (dir.to_owned(), task_id.to_owned(), epoch);
    let live = Arc::new(Live {
        started: peri_time::monotonic_now(),
        activity: Mutex::new("loading".to_owned()),
        notify,
    });
    ACTIVE.lock().insert(key.clone(), live.clone());
    (live.notify)();
    ActivityGuard { key, live }
}

fn activity_label(name: &str) -> &str {
    if (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        name
    } else {
        "tool"
    }
}

impl ActivityGuard {
    pub(super) fn progress(&self) -> Arc<dyn Fn(&str) + Send + Sync> {
        let weak = Arc::downgrade(&self.live);
        Arc::new(move |name| {
            let Some(live) = weak.upgrade() else { return };
            let label = activity_label(name);
            {
                let mut current = live.activity.lock();
                if current.as_str() == label {
                    return;
                }
                label.clone_into(&mut current);
            }
            (live.notify)();
        })
    }
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        {
            let mut active = ACTIVE.lock();
            if !active
                .get(&self.key)
                .is_some_and(|item| Arc::ptr_eq(item, &self.live))
            {
                return;
            }
            active.remove(&self.key);
        }
        (self.live.notify)();
    }
}

async fn lookup(dir: &Path, task_id: &str, created_at: &str) -> Option<Binding> {
    let dir = dir.to_owned();
    let id = task_id.to_owned();
    let b = tokio::task::spawn_blocking(move || continuity::lookup(&dir, &id))
        .await
        .ok()??;
    // A Board reset can reuse a numeric task ID.
    (!created_at.is_empty() && b.created_at == created_at && b.epoch > 0).then_some(b)
}

fn worker(dir: &Path, session_id: &str, b: Binding) -> Option<Worker> {
    let id = Uuid::parse_str(&b.thread_id).ok()?;
    let key = (dir.to_owned(), b.task_id, b.epoch);
    let live = ACTIVE
        .lock()
        .get(&key)
        .cloned()
        .filter(|_| b.finished_at.is_none());
    let start = DateTime::parse_from_rfc3339(&b.started_at).ok()?;
    let elapsed_ms = match &live {
        Some(live) => peri_time::elapsed_since(live.started).as_millis() as u64,
        None => b
            .finished_at
            .as_deref()
            .and_then(|end| DateTime::parse_from_rfc3339(end).ok())
            .map_or(0, |end| (end - start).num_milliseconds().max(0) as u64),
    };
    Some(Worker {
        session_id: if b.initialized && b.parent_id == session_id {
            b.thread_id
        } else {
            String::new()
        },
        agent_id: id.as_u64_pair().1.to_string(),
        activity: live.as_ref().map(|live| live.activity.lock().clone()),
        started_at: Some(b.started_at),
        elapsed_ms,
        attempt: b.epoch,
        active: live.is_some(),
    })
}

pub(in crate::host) async fn worker_view(
    environment: &SessionEnvironment,
    session_id: &str,
    task_id: &str,
    created_at: &str,
) -> Option<Worker> {
    let dir = &environment.board_input()?.dir;
    worker(dir, session_id, lookup(dir, task_id, created_at).await?)
}

const PAGE_BYTES: usize = 256 * 1024;

// Compact enough for the Board cursor field. This is a position, never a
// capability. The child and its owner are rederived on every request.
fn encode_cursor(tail: &HistoryCommittedTail, anchor: MessageId) -> Option<String> {
    Some(format!(
        "{}:{}:{}:{}",
        Uuid::parse_str(&tail.thread_id).ok()?.simple(),
        tail.entry_id.as_uuid().simple(),
        tail.position,
        anchor.as_uuid().simple()
    ))
}

fn plan(thread: &ThreadId, cursor: Option<&str>, limit: usize) -> Option<HistoryWindowPagePlan> {
    let limit = limit.clamp(1, 99);
    let direction = HistoryWindowDirection::Before;
    let Some(cursor) = cursor else {
        return Some(HistoryWindowPagePlan::open(
            HistorySource::Own,
            None,
            direction,
            limit,
            0,
            PAGE_BYTES,
        ));
    };
    if cursor.len() > 128 {
        return None;
    }
    let mut parts = cursor.split(':');
    let session = Uuid::parse_str(parts.next()?).ok()?;
    if session != Uuid::parse_str(thread).ok()? {
        return None;
    }
    let entry = MessageId::from(Uuid::parse_str(parts.next()?).ok()?);
    let position = parts.next()?.parse::<u64>().ok()?;
    if position > i64::MAX as u64 {
        return None;
    }
    let anchor = MessageId::from(Uuid::parse_str(parts.next()?).ok()?);
    let tail = HistoryCommittedTail::new(thread, entry, position);
    if parts.next().is_some() || encode_cursor(&tail, anchor).as_deref() != Some(cursor) {
        return None;
    }
    Some(HistoryWindowPagePlan::page(
        HistorySource::Own,
        anchor,
        direction,
        limit,
        PAGE_BYTES,
        Some(tail),
    ))
}

fn visible_text(message: &BaseMessage) -> Option<(&'static str, String)> {
    let actor = match message {
        BaseMessage::Human { .. } => "user",
        BaseMessage::Ai { .. } => "assistant",
        BaseMessage::System { .. } | BaseMessage::Tool { .. } => return None,
    };
    // Text only. No reasoning, tool arguments/results or provider metadata.
    let mut text = strip_system_reminders(&message.content());
    text.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    for tool in message.tool_calls() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str("· ");
        text.push_str(activity_label(&tool.name));
    }
    (!text.trim().is_empty()).then_some((actor, text))
}

fn project(entry: &HistoryWindowEntry) -> Option<Message> {
    let (actor, text) = match entry {
        HistoryWindowEntry::Loaded(item) => visible_text(item.payload.as_message()?)?,
        HistoryWindowEntry::Oversized { role, .. } => {
            let actor = match role {
                HistoryEntryRole::User => "user",
                HistoryEntryRole::Assistant => "assistant",
                _ => return None,
            };
            (actor, "[message exceeds Board preview budget]".to_owned())
        }
    };
    Some(Message {
        id: entry.entry_id().as_uuid().to_string(),
        actor: actor.to_owned(),
        text,
        ..Message::default()
    })
}

fn resource_error(error: SessionResourceError) -> String {
    match error.kind() {
        SessionResourceErrorKind::NotFound => "not_found",
        SessionResourceErrorKind::Cursor(_) | SessionResourceErrorKind::HistoryWindow(_) => {
            "invalid_cursor"
        }
        _ => "board_unavailable",
    }
    .into()
}

fn owned_child(b: &Binding, meta: &ThreadMeta) -> bool {
    meta.id == b.thread_id
        && meta.hidden
        && meta.parent_thread_id.as_ref() == Some(&b.parent_id)
        && meta.title.as_deref() == Some(&format!("workflow:board:task:{}", b.task_id))
}

pub(in crate::host) async fn history(
    environment: &SessionEnvironment,
    session_id: &str,
    task_id: &str,
    created_at: &str,
    cursor_in: Option<&str>,
    limit: usize,
) -> Result<Messages, String> {
    let dir = &environment.board_input().ok_or("not_found")?.dir;
    let b = lookup(dir, task_id, created_at).await.ok_or("not_found")?;
    if b.parent_id != session_id || b.thread_id == session_id {
        return Err("forbidden".into());
    }
    if !b.initialized {
        return Err("not_found".into());
    }
    let resources = &environment.cfg.session_resources;
    let meta = resources
        .load_session_meta(&b.thread_id)
        .await
        .map_err(resource_error)?;
    if !owned_child(&b, &meta) {
        return Err("forbidden".into());
    }
    let parent = resources
        .load_session_binding(&b.parent_id)
        .await
        .map_err(resource_error)?;
    if !matches!(parent, BindingState::Bound(_))
        || parent
            != resources
                .load_session_binding(&b.thread_id)
                .await
                .map_err(resource_error)?
    {
        return Err("forbidden".into());
    }
    let plan = plan(&b.thread_id, cursor_in, limit).ok_or("invalid_cursor")?;
    let rows = resources
        .load_history_window_page(&b.thread_id, &plan)
        .await
        .map_err(resource_error)?;
    let next = rows
        .before_cursor_anchor
        .and_then(|anchor| encode_cursor(rows.committed_tail.as_ref()?, anchor));
    Ok(Messages {
        messages: rows.entries.iter().filter_map(project).collect(),
        cursor: next,
        ..Messages::default()
    })
}

#[cfg(test)]
#[path = "visibility_test.rs"]
mod tests;
