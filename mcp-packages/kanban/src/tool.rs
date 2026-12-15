//! `Kanban` 工具：单个 `action` 参数覆盖看板全部读写（设计 §5）。
//!
//! 工具只维护看板状态；分派、执行与验收由各级 Agent 通过其他工具完成。

use std::collections::HashSet;
use std::fmt::{self, Debug, Formatter};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_agent::tools::{BaseTool, ContextRetention, ToolContext};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::KanbanStore;
use crate::types::{
    completed_task_ids, find_dependency_cycle, new_item_id, new_task_id, normalize_notes,
    notes_contains_h2, single_line, task_order, text_length_error, validate_item_id,
    validate_task_id, Item, ItemStatus, KanbanError, KanbanErrorKind, Priority, Task, TaskStatus,
    MAX_ITEM_TEXT_CHARS, MAX_TITLE_CHARS,
};

mod handlers;

const KANBAN_DESCRIPTION: &str = "Manage the persistent task → item board under .peri/kanban/, shared by all agents in this workspace.

Actions:
- create_task: create a pending task (title; optional description/priority/assignee/depends_on/acceptance/notes).
- add_item: append one acceptance item to a task.
- update_task: change fields or status. ready requires all dependencies done and at least one acceptance item. running requires executor_task_id + child_thread_id and increments attempts. A new attempt reopens all checks. verifying requires a verifier_task_id distinct from executor_task_id. Replaying an existing receipt is safe, but conflicting dispatch ids are rejected. done requires every item done/skipped and at least one done. blocked/failed/cancelled require reason. Dependencies are mutable only in pending/ready/blocked/failed (a failed task can replace a cancelled dependency before returning to ready); items freeze when the task is done/cancelled.
- update_item: change item status/text while its task is not done/cancelled.
- get_task: view=summary (default) or full for the task brief, file references and acceptance items.
- query: list tasks across the board; filters status/assignee/ready_only.

Rules:
1. Read the current card before updating your part. For add_item, update_item and update_task, send expected_attempts from the original assignment. If stale, reconcile with the parent; do not relabel old evidence. Use this tool for board changes, never edit the board files directly.
2. A task must carry acceptance items before it can be ready; record dispatch references when moving to running/verifying.
3. Keep execution and verification separate; never mark done before independent verification passes.
4. Keep detailed briefs and evidence in workspace files. Put short instructions and relative file paths in notes, and a summary with evidence paths in result. Task titles are at most 40 characters and acceptance items at most 60 characters, each on one line; over-limit writes are rejected, so shorten the text instead of truncating.
5. Never write secrets, credentials, tokens, or sensitive content to the board.
6. ready_candidates are pending/blocked/failed tasks whose dependencies and acceptance preconditions are satisfied; promote them explicitly. blocked_by lists unfinished dependencies. stale_dispatch marks running/verifying tasks whose dispatch references are incomplete; unverified_dispatch means no live dispatch probe is available.";

/// 模型可见名固定为 `Kanban`；direct 工具，不经过 ToolSearch。
pub struct KanbanTool {
    store: Arc<KanbanStore>,
    /// 进程级共享锁（同 workspace root）；每个 action 从 load 到 save 全程持有。
    operation_lock: Arc<Mutex<()>>,
    /// 本次 dispatch 的取消位；外层 future 被 drop 时由 [`CancelOnDrop`] 置位。
    cancelled: Arc<AtomicBool>,
}

/// 外层 future 被取消（drop）时置位；正常完成必须显式 disarm。
struct CancelOnDrop {
    cancelled: Arc<AtomicBool>,
    armed: bool,
}

impl CancelOnDrop {
    fn new(cancelled: Arc<AtomicBool>) -> Self {
        Self {
            cancelled,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.cancelled.store(true, Ordering::SeqCst);
        }
    }
}

impl Debug for KanbanTool {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KanbanTool")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl KanbanTool {
    #[must_use]
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let store = Arc::new(KanbanStore::new(workspace_root));
        let operation_lock = store.operation_lock();
        Self {
            store,
            operation_lock,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub fn from_store(store: Arc<KanbanStore>) -> Self {
        let operation_lock = store.operation_lock();
        Self {
            store,
            operation_lock,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub fn store(&self) -> &KanbanStore {
        &self.store
    }

    #[cfg(test)]
    pub(super) fn operation_lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.operation_lock)
    }

    /// spawn_blocking 中的工作副本：共享 store 与 operation lock，携带本次取消位。
    fn worker(&self, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            store: Arc::clone(&self.store),
            operation_lock: Arc::clone(&self.operation_lock),
            cancelled,
        }
    }

    /// 提交边界检查：取消位否决即不 rename。
    fn save_task(&self, board: &[Task], task: &Task) -> Result<(), KanbanError> {
        let cancelled = Arc::clone(&self.cancelled);
        self.store
            .save_task_with_check(board, task, &move || !cancelled.load(Ordering::SeqCst))
    }

    fn dispatch(&self, input: Value, session_id: Option<&str>) -> Result<String, KanbanError> {
        let Value::Object(mut object) = input else {
            return Err(KanbanError::invalid_argument(
                "Kanban input must be a JSON object",
            ));
        };
        let action = object
            .remove("action")
            .ok_or_else(|| KanbanError::invalid_argument("missing required argument 'action'"))?;
        let action = action
            .as_str()
            .ok_or_else(|| KanbanError::invalid_argument("'action' must be a string"))?;
        let arguments = Value::Object(object);

        match action {
            "create_task" => {
                let args: CreateTaskArgs = parse_args(arguments)?;
                self.create_task(args, session_id)
            }
            "add_item" => {
                let args: AddItemArgs = parse_args(arguments)?;
                self.add_item(args)
            }
            "update_task" => {
                let args: UpdateTaskArgs = parse_args(arguments)?;
                self.update_task(args)
            }
            "update_item" => {
                let args: UpdateItemArgs = parse_args(arguments)?;
                self.update_item(args)
            }
            "get_task" => {
                let args: GetTaskArgs = parse_args(arguments)?;
                self.get_task(args)
            }
            "query" => {
                let args: QueryArgs = parse_args(arguments)?;
                self.query(args)
            }
            other => Err(KanbanError::invalid_argument(format!(
                "unknown action '{other}'; expected create_task, add_item, update_task, update_item, get_task or query"
            ))),
        }
    }
}

#[async_trait]
impl BaseTool for KanbanTool {
    fn name(&self) -> &str {
        "Kanban"
    }

    fn description(&self) -> &str {
        KANBAN_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "create_task", "add_item", "update_task",
                        "update_item", "get_task", "query"
                    ],
                    "description": "The kanban operation to perform."
                },
                "task_id": { "type": "string", "description": "Task id (task-<uuid-v7>)." },
                "expected_attempts": {
                    "type": "integer", "minimum": 0, "maximum": 4294967295_u64,
                    "description": "Optional task.attempts before add_item, update_item or update_task. A mismatch rejects the write, even on replay."
                },
                "item_id": { "type": "string", "description": "Acceptance item id (item-<uuid-v7>)." },
                "title": { "type": "string", "description": "Task title (single line, max 40 characters)." },
                "description": { "type": "string", "description": "Task description." },
                "priority": {
                    "type": "string",
                    "enum": ["P0", "P1", "P2", "P3"],
                    "description": "Priority; defaults to P2."
                },
                "status": {
                    "type": "string",
                    "description": "Target status. Task: pending|ready|running|blocked|verifying|failed|done|cancelled. Item: pending|in_progress|done|skipped."
                },
                "assignee": { "type": "string", "description": "Task assignee label." },
                "depends_on": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Task ids on the same board that must be done first."
                },
                "acceptance": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Acceptance item texts to create with a new task; each single line, max 60 characters."
                },
                "notes": { "type": "string", "description": "Task notes and workspace-relative brief paths. Empty clears the section." },
                "result": { "type": "string", "description": "Single-line summary with workspace-relative evidence paths." },
                "reason": { "type": "string", "description": "Required for blocked/failed/cancelled." },
                "executor_task_id": { "type": "string", "description": "Background executor task id for running." },
                "child_thread_id": { "type": "string", "description": "Executor child thread id for running." },
                "verifier_task_id": { "type": "string", "description": "Verifier task id for verifying." },
                "text": { "type": "string", "description": "Acceptance item text (single line, max 60 characters)." },
                "view": {
                    "type": "string",
                    "enum": ["summary", "full"],
                    "description": "get_task view; defaults to summary."
                },
                "ready_only": { "type": "boolean", "description": "query: return only tasks whose status is ready." }
            },
            "required": ["action"],
            "allOf": [
                {
                    "if": {
                        "properties": { "action": { "const": "create_task" } },
                        "required": ["action"]
                    },
                    "then": { "required": ["title"] }
                },
                {
                    "if": {
                        "properties": { "action": { "const": "add_item" } },
                        "required": ["action"]
                    },
                    "then": { "required": ["task_id", "text"] }
                },
                {
                    "if": {
                        "properties": { "action": { "const": "update_task" } },
                        "required": ["action"]
                    },
                    "then": { "required": ["task_id"] }
                },
                {
                    "if": {
                        "properties": { "action": { "const": "update_item" } },
                        "required": ["action"]
                    },
                    "then": { "required": ["task_id", "item_id"] }
                },
                {
                    "if": {
                        "properties": { "action": { "const": "get_task" } },
                        "required": ["action"]
                    },
                    "then": { "required": ["task_id"] }
                }
            ],
            "additionalProperties": false
        })
    }

    fn is_direct(&self) -> bool {
        true
    }

    fn namespace(&self) -> Option<&str> {
        Some("coordination")
    }

    fn context_retention(&self) -> ContextRetention {
        ContextRetention::StateBearing
    }

    async fn invoke(
        &self,
        input: Value,
        ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        // 看板读写是同步 std::fs；移出 async worker，避免阻塞 runtime。
        // 外层 future 被取消时 Drop guard 置位，工作线程在 rename 前看到并回滚。
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut cancel_guard = CancelOnDrop::new(Arc::clone(&cancelled));
        let worker = self.worker(Arc::clone(&cancelled));
        let session_id = ctx.session_id.clone();
        let result =
            tokio::task::spawn_blocking(move || worker.dispatch(input, session_id.as_deref()))
                .await;
        cancel_guard.disarm();
        match result {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(error)) => Err(Box::new(error) as Box<dyn std::error::Error + Send + Sync>),
            Err(error) => Err(Box::new(KanbanError::new(
                KanbanErrorKind::IoError,
                format!("kanban action worker failed: {error}"),
            )) as Box<dyn std::error::Error + Send + Sync>),
        }
    }
}

// ─── 参数 ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTaskArgs {
    /// 单行标题，≤ [`MAX_TITLE_CHARS`] 字符。
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    priority: Option<Priority>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    depends_on: Option<Vec<String>>,
    /// 每项单行文本，≤ [`MAX_ITEM_TEXT_CHARS`] 字符。
    #[serde(default)]
    acceptance: Option<Vec<String>>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AddItemArgs {
    task_id: String,
    #[serde(default)]
    expected_attempts: Option<u32>,
    /// 单行文本，≤ [`MAX_ITEM_TEXT_CHARS`] 字符。
    text: String,
    #[serde(default)]
    status: Option<ItemStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateTaskArgs {
    task_id: String,
    #[serde(default)]
    expected_attempts: Option<u32>,
    #[serde(default)]
    status: Option<TaskStatus>,
    /// 单行标题，≤ [`MAX_TITLE_CHARS`] 字符。
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    priority: Option<Priority>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    depends_on: Option<Vec<String>>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    executor_task_id: Option<String>,
    #[serde(default)]
    child_thread_id: Option<String>,
    #[serde(default)]
    verifier_task_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateItemArgs {
    task_id: String,
    #[serde(default)]
    expected_attempts: Option<u32>,
    item_id: String,
    #[serde(default)]
    status: Option<ItemStatus>,
    /// 单行文本，≤ [`MAX_ITEM_TEXT_CHARS`] 字符。
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum TaskViewKind {
    #[default]
    Summary,
    Full,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetTaskArgs {
    task_id: String,
    #[serde(default)]
    view: Option<TaskViewKind>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryArgs {
    #[serde(default)]
    status: Option<TaskStatus>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    ready_only: Option<bool>,
}

// ─── 视图 ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Serialize)]
struct ItemCounts {
    total: usize,
    pending: usize,
    in_progress: usize,
    done: usize,
    skipped: usize,
}

impl ItemCounts {
    fn new(items: &[Item]) -> Self {
        let mut counts = Self {
            total: items.len(),
            ..Self::default()
        };
        for item in items {
            match item.status {
                ItemStatus::Pending => counts.pending += 1,
                ItemStatus::InProgress => counts.in_progress += 1,
                ItemStatus::Done => counts.done += 1,
                ItemStatus::Skipped => counts.skipped += 1,
            }
        }
        counts
    }
}

#[derive(Debug, Serialize)]
struct TaskView {
    id: String,
    title: String,
    status: TaskStatus,
    priority: Priority,
    created: String,
    updated: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    assignee: Option<String>,
    depends_on: Vec<String>,
    attempts: u32,
    blocked_by: Vec<String>,
    stale_dispatch: bool,
    unverified_dispatch: bool,
    item_counts: ItemCounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    executor_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    child_thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verifier_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl TaskView {
    fn new(task: &Task, done: &HashSet<&str>) -> Self {
        let active = matches!(task.status, TaskStatus::Running | TaskStatus::Verifying);
        let stale = task.stale_dispatch();
        Self {
            id: task.id.clone(),
            title: task.title.clone(),
            status: task.status,
            priority: task.priority,
            created: task.created.clone(),
            updated: task.updated.clone(),
            owner_session: task.owner_session.clone(),
            assignee: task.assignee.clone(),
            depends_on: task.depends_on.clone(),
            attempts: task.attempts,
            blocked_by: task.blocked_by_in(done),
            stale_dispatch: stale,
            unverified_dispatch: active && !stale,
            item_counts: ItemCounts::new(&task.items),
            executor_task_id: task.executor_task_id.clone(),
            child_thread_id: task.child_thread_id.clone(),
            verifier_task_id: task.verifier_task_id.clone(),
            result: task.result.clone(),
            reason: task.reason.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
struct TaskDetail {
    #[serde(flatten)]
    summary: TaskView,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
    items: Vec<ItemView>,
}

impl TaskDetail {
    fn new(task: &Task, done: &HashSet<&str>) -> Self {
        Self {
            summary: TaskView::new(task, done),
            description: task.description.clone(),
            notes: task.notes.clone(),
            items: task.items.iter().map(ItemView::new).collect(),
        }
    }
}

#[derive(Debug, Serialize)]
struct ItemView {
    id: String,
    text: String,
    status: ItemStatus,
}

impl ItemView {
    fn new(item: &Item) -> Self {
        Self {
            id: item.id.clone(),
            text: item.text.clone(),
            status: item.status,
        }
    }
}

#[derive(Debug, Serialize)]
struct ReadyCandidate {
    task_id: String,
    title: String,
    status: TaskStatus,
    priority: Priority,
}

// ─── 辅助 ──────────────────────────────────────────────────────────────────────

fn parse_args<T: DeserializeOwned>(value: Value) -> Result<T, KanbanError> {
    serde_json::from_value(value)
        .map_err(|error| KanbanError::invalid_argument(format!("invalid arguments: {error}")))
}

fn to_json(value: Value) -> String {
    serde_json::to_string(&value).expect("kanban response is serializable")
}

fn clean_opt(value: String) -> Option<String> {
    let value = single_line(&value);
    (!value.is_empty()).then_some(value)
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value.and_then(clean_opt)
}

fn require_title(value: String, field: &str) -> Result<String, KanbanError> {
    let value = single_line(&value);
    if value.is_empty() {
        return Err(KanbanError::invalid_argument(format!(
            "{field} must not be empty"
        )));
    }
    if let Some(message) = text_length_error(field, &value, MAX_TITLE_CHARS) {
        return Err(KanbanError::invalid_argument(message));
    }
    Ok(value)
}

/// 验收项文本与标题共用单行规范化，但使用独立的 60 字符上限。
fn require_item_text(value: String, field: &str) -> Result<String, KanbanError> {
    let text = single_line(&value);
    if text.is_empty() {
        return Err(KanbanError::invalid_argument(format!(
            "{field} must not be empty"
        )));
    }
    if let Some(message) = text_length_error(field, &text, MAX_ITEM_TEXT_CHARS) {
        return Err(KanbanError::invalid_argument(message));
    }
    Ok(text)
}

fn clean_notes(value: String) -> Result<Option<String>, KanbanError> {
    let notes = normalize_notes(&value);
    if let Some(notes) = &notes {
        if notes_contains_h2(notes) {
            return Err(KanbanError::invalid_argument(
                "notes must not contain an H2 heading",
            ));
        }
    }
    Ok(notes)
}

fn find_task_index(board: &[Task], task_id: &str) -> Result<usize, KanbanError> {
    validate_task_id(task_id).map_err(KanbanError::invalid_argument)?;
    board
        .iter()
        .position(|task| task.id == task_id)
        .ok_or_else(|| KanbanError::not_found(format!("task {task_id} does not exist")))
}

fn resolve_dependencies(
    board: &[Task],
    task_id: &str,
    dependencies: Vec<String>,
) -> Result<Vec<String>, KanbanError> {
    let mut seen = HashSet::new();
    let mut resolved = Vec::with_capacity(dependencies.len());
    for dependency in dependencies {
        validate_task_id(&dependency).map_err(KanbanError::invalid_argument)?;
        if dependency == task_id {
            return Err(KanbanError::dependency_cycle(format!(
                "task {task_id} cannot depend on itself"
            )));
        }
        if board.iter().all(|task| task.id != dependency) {
            return Err(KanbanError::dependency_unmet(format!(
                "task {task_id} depends on unknown task {dependency}"
            )));
        }
        if !seen.insert(dependency.clone()) {
            return Err(KanbanError::invalid_argument(format!(
                "task {task_id} declares dependency {dependency} more than once"
            )));
        }
        resolved.push(dependency);
    }
    Ok(resolved)
}

/// item id 只在所属 task 内唯一；生成后只需避开该 task 已有 item。
fn next_item_id(items: &[Item]) -> String {
    loop {
        let candidate = new_item_id();
        if items.iter().all(|item| item.id != candidate) {
            return candidate;
        }
    }
}

/// ready 候选按 board 顺序返回（priority → created → id），不再有组级闸门。
fn ready_candidates(board: &[Task], done: &HashSet<&str>) -> Vec<ReadyCandidate> {
    let mut ordered: Vec<&Task> = board.iter().collect();
    ordered.sort_by(|left, right| task_order(left, right));
    ordered
        .into_iter()
        .filter(|task| {
            matches!(
                task.status,
                TaskStatus::Pending | TaskStatus::Blocked | TaskStatus::Failed
            ) && task.has_acceptance()
                && task.depends_on.iter().all(|id| done.contains(id.as_str()))
        })
        .map(|task| ReadyCandidate {
            task_id: task.id.clone(),
            title: task.title.clone(),
            status: task.status,
            priority: task.priority,
        })
        .collect()
}

fn task_transition_error(task: &Task, next: TaskStatus) -> KanbanError {
    let allowed = task
        .status
        .allowed_next()
        .iter()
        .map(|status| status.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    KanbanError::invalid_transition(format!(
        "task {} is {}; cannot move to {}. Allowed: {}",
        task.id,
        task.status.as_str(),
        next.as_str(),
        allowed
    ))
}
