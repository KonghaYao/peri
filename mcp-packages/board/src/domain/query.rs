//! Read projections for Coordinator and the inline panel.
use super::{invalid, label, meta, profile_of, required, Operation, Result, DEFAULT_CHANNEL, PLAN};
use peri_acp_types::board::SUMMARY_TASK_LIMIT;
use rs_board::{Message, TaskState, TaskSummary};
use serde_json::{json, Value};

const PAGE: usize = 500;

pub(super) fn rank(state: TaskState) -> u8 {
    match state {
        TaskState::Failed => 0,
        TaskState::Blocked => 1,
        TaskState::Claimed => 2,
        TaskState::Ready => 3,
        TaskState::Waiting => 4,
        TaskState::Completed => 5,
        TaskState::Canceled => 6,
    }
}

pub(super) fn project(root: &Message, replies: u64) -> Result<Value> {
    let task = meta(root)?;
    let actor = task
        .claim
        .as_ref()
        .map(|claim| claim.actor.as_str())
        .or(task.assignee.as_deref())
        .map(profile_of)
        .unwrap_or_default();
    let reason = task
        .blocked
        .as_ref()
        .map(|b| b.reason.as_str())
        .or(task.reason.as_deref())
        .unwrap_or_default();
    let mut labels = root.labels.clone();
    labels.shift_remove(super::SESSION);
    Ok(json!({
        "id": root.id, "channel":root.channel, "planId":label(root, PLAN),
        "text":root.text, "state":task.state, "actor":actor,
        "needs":task.needs, "reason":reason, "result":task.result.as_deref().unwrap_or_default(),
        "epoch":task.epoch, "replies":replies, "labels":labels,
        "createdAt":root.created_at, "version":root.version,
    }))
}

impl Operation<'_> {
    pub(super) fn project_status(&self, root: &Message, replies: u64) -> Result<Value> {
        let mut item = project(root, replies)?;
        let task = meta(root)?;
        item["paused"] = json!(!self.journal.active(root) && !self.journal.canceled(root));
        if !matches!(task.state, TaskState::Ready | TaskState::Waiting) {
            if let Some(attempt) = self
                .journal
                .claims
                .values()
                .find(|r| r.task_id == root.id && r.epoch == task.epoch)
            {
                item["actor"] = json!(attempt.actor);
                let end = attempt.ended_ms.unwrap_or_else(super::journal::now_ms);
                item["elapsedMs"] = json!(end.saturating_sub(attempt.started_ms));
            }
        }
        Ok(item)
    }

    pub(super) fn list(&self, channel: Option<&str>) -> Result<Vec<TaskSummary>> {
        let mut all = Vec::new();
        let mut after = String::new();
        loop {
            let page = self.client.tasks(channel, &after, PAGE)?;
            let count = page.tasks.len();
            all.extend(page.tasks);
            if count < PAGE {
                return Ok(all);
            }
            if page.cursor.is_empty() || page.cursor == after {
                return Err(invalid("task page cursor did not advance"));
            }
            after = page.cursor;
        }
    }

    pub(super) fn status(&self) -> Result<Value> {
        let view = self.args["view"].as_str().unwrap_or("summary");
        let cursor = self.args["cursor"].as_str().unwrap_or("");
        let limit = self.args["limit"].as_u64().unwrap_or(50).clamp(1, 200) as usize;
        if view == "thread" {
            let id = required(self.args, "taskId")?;
            let after = if cursor.is_empty() { id } else { cursor };
            let thread = self.client.thread_after(id, after, limit + 1)?;
            if thread.message.id != id || !self.journal.published(&thread.message) {
                return Err(invalid("thread not in a published plan"));
            }
            let page = thread.replies.iter().take(limit);
            let messages = page
                .map(|m| {
                    let mut labels = m.labels.clone();
                    labels.shift_remove("peri.source");
                    json!({
                        "id":m.id, "taskId":id, "text":m.text, "actor":profile_of(&m.by.actor),
                        "createdAt":m.created_at, "labels":labels,
                    })
                })
                .collect::<Vec<_>>();
            let next = if thread.replies.len() > limit {
                thread.replies[limit - 1].id.as_str()
            } else {
                ""
            };
            return Ok(json!({
                "channel":thread.message.channel, "messages": messages,
                "tasks":[self.project_status(&thread.message, thread.replies.len() as u64)?],
                "cursor":next,
            }));
        }
        if !matches!(view, "summary" | "tasks") {
            return Err(invalid("unknown BoardStatus view"));
        }
        let plan_id = if view == "tasks" && self.args.get("planId").is_some() {
            Some(required(self.args, "planId")?)
        } else {
            None
        };
        let channel = self.args["channel"].as_str().filter(|c| !c.is_empty());
        let mut entries = self.list(channel)?;
        entries.retain(|row| self.journal.published(&row.message));
        if let Some(plan_id) = plan_id {
            entries.retain(|row| {
                label(&row.message, super::SESSION) == self.session
                    && label(&row.message, PLAN) == plan_id
            });
        }
        let mut counts = json!({"total":entries.len(),"failed":0,"blocked":0,"claimed":0,"ready":0,"waiting":0,"completed":0,"canceled":0});
        for row in &entries {
            let n = &mut counts[meta(&row.message)?.state.as_str()];
            *n = json!(n.as_u64().unwrap_or_default() + 1);
        }
        let first_channel = entries.first().map(|e| e.message.channel.as_str());
        let same = entries
            .iter()
            .all(|e| Some(e.message.channel.as_str()) == first_channel);
        let display = channel
            .unwrap_or_else(|| {
                if same {
                    first_channel.unwrap_or(DEFAULT_CHANNEL)
                } else {
                    "*"
                }
            })
            .to_owned();
        let order = self.args["sort"].as_str().unwrap_or("id");
        let state = self.args["state"].as_str().unwrap_or("all");
        if view == "summary" {
            // Active exceptions ordered by the same state rank as sort=state:
            // failed, blocked, then claimed. Counts above still cover all states.
            entries.retain(|row| {
                row.message
                    .task
                    .as_ref()
                    .is_some_and(|t| rank(t.state) <= rank(TaskState::Claimed))
            });
        } else if state != "all" && !state.is_empty() {
            let state: TaskState = state.parse().map_err(invalid)?;
            entries.retain(|row| row.message.task.as_ref().is_some_and(|t| t.state == state));
        }
        if order == "state" || view == "summary" {
            entries.sort_by_key(|row| row.message.task.as_ref().map(|task| rank(task.state)));
        }
        let start = if cursor.is_empty() || view == "summary" {
            0
        } else {
            entries
                .iter()
                .position(|row| row.message.id == cursor)
                .ok_or_else(|| invalid("stale page cursor, refresh the first page"))?
                + 1
        };
        let end = entries.len().min(
            start
                + if view == "summary" {
                    SUMMARY_TASK_LIMIT
                } else {
                    limit
                },
        );
        let mut tasks = Vec::new();
        for row in &entries[start..end] {
            tasks.push(self.project_status(&row.message, row.replies)?);
        }
        let next = if end < entries.len() && view != "summary" {
            entries[end - 1].message.id.as_str()
        } else {
            ""
        };
        Ok(json!({"channel":display,"cursor":next,"counts":counts,"tasks":tasks,"messages":[]}))
    }
}
