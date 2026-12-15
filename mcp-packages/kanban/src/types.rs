//! Kanban 领域模型：task → item、状态机、id 规则与共享错误。
//!
//! 规则单一权威：Markdown parser 与 `Kanban` 工具都只调用本模块的迁移表和结构校验，
//! 不各自复制状态语义。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const TASK_ID_PREFIX: &str = "task-";
pub const ITEM_ID_PREFIX: &str = "item-";

/// task 标题软上限（按 Unicode 字符计）。超限拒绝写入，不做截断。
pub const MAX_TITLE_CHARS: usize = 40;
/// 验收项文本软上限（按 Unicode 字符计）。超限拒绝写入，不做截断。
pub const MAX_ITEM_TEXT_CHARS: usize = 60;

/// 超限时返回包含字段、上限、当前长度与精简提示的错误消息。
#[must_use]
pub fn text_length_error(field: &str, value: &str, limit: usize) -> Option<String> {
    let length = value.chars().count();
    (length > limit).then(|| {
        format!(
            "{field} is too long: {length} characters (limit {limit}); please shorten it to one short line"
        )
    })
}

// ─── 错误 ──────────────────────────────────────────────────────────────────────

/// 结构化错误码（设计 §5 响应约定）。新增码必须同步错误展示与调用方匹配。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KanbanErrorKind {
    NotFound,
    ParseError,
    InvalidTransition,
    MissingAcceptance,
    DependencyUnmet,
    DependencyCycle,
    IoError,
    InvalidArgument,
}

impl KanbanErrorKind {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::ParseError => "parse_error",
            Self::InvalidTransition => "invalid_transition",
            Self::MissingAcceptance => "missing_acceptance",
            Self::DependencyUnmet => "dependency_unmet",
            Self::DependencyCycle => "dependency_cycle",
            Self::IoError => "io_error",
            Self::InvalidArgument => "invalid_argument",
        }
    }
}

/// 带文件与行号上下文的看板错误。`Display` 直接作为工具错误文本返回给模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanbanError {
    kind: KanbanErrorKind,
    path: Option<PathBuf>,
    line: Option<usize>,
    message: String,
}

impl KanbanError {
    #[must_use]
    pub fn new(kind: KanbanErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            path: None,
            line: None,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(KanbanErrorKind::InvalidArgument, message)
    }

    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(KanbanErrorKind::NotFound, message)
    }

    #[must_use]
    pub fn invalid_transition(message: impl Into<String>) -> Self {
        Self::new(KanbanErrorKind::InvalidTransition, message)
    }

    #[must_use]
    pub fn missing_acceptance(message: impl Into<String>) -> Self {
        Self::new(KanbanErrorKind::MissingAcceptance, message)
    }

    #[must_use]
    pub fn dependency_unmet(message: impl Into<String>) -> Self {
        Self::new(KanbanErrorKind::DependencyUnmet, message)
    }

    #[must_use]
    pub fn dependency_cycle(message: impl Into<String>) -> Self {
        Self::new(KanbanErrorKind::DependencyCycle, message)
    }

    #[must_use]
    pub fn dependency_unmet_at(
        source: Option<&Path>,
        line: usize,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind: KanbanErrorKind::DependencyUnmet,
            path: source.map(Path::to_path_buf),
            line: Some(line),
            message: message.into(),
        }
    }

    #[must_use]
    pub fn dependency_cycle_at(
        source: Option<&Path>,
        line: usize,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind: KanbanErrorKind::DependencyCycle,
            path: source.map(Path::to_path_buf),
            line: Some(line),
            message: message.into(),
        }
    }

    /// 解析错误：调用方负责给出行号；`source` 为 `None` 时只带原因（内存解析）。
    #[must_use]
    pub fn parse(source: Option<&Path>, line: usize, message: impl Into<String>) -> Self {
        Self {
            kind: KanbanErrorKind::ParseError,
            path: source.map(Path::to_path_buf),
            line: Some(line),
            message: message.into(),
        }
    }

    #[must_use]
    pub fn io(path: &Path, context: impl Into<String>, error: &std::io::Error) -> Self {
        Self {
            kind: KanbanErrorKind::IoError,
            path: Some(path.to_path_buf()),
            line: None,
            message: format!("{}: {error}", context.into()),
        }
    }

    /// 写入在提交边界前被取消：原文件未变，临时文件已清理。
    #[must_use]
    pub fn cancelled(path: &Path) -> Self {
        Self {
            kind: KanbanErrorKind::IoError,
            path: Some(path.to_path_buf()),
            line: None,
            message: "kanban write cancelled before commit".to_string(),
        }
    }

    #[must_use]
    pub fn with_path(mut self, path: &Path) -> Self {
        self.path = Some(path.to_path_buf());
        self
    }

    #[must_use]
    pub fn with_line(mut self, line: usize) -> Self {
        self.line = Some(line);
        self
    }

    #[must_use]
    pub const fn kind(&self) -> KanbanErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.kind.code()
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub const fn line(&self) -> Option<usize> {
        self.line
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for KanbanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "[kanban:{}]", self.kind.code())?;
        if let Some(path) = &self.path {
            write!(formatter, " {}", path.display())?;
            if let Some(line) = self.line {
                write!(formatter, ":{line}")?;
            }
            formatter.write_str(":")?;
        } else if let Some(line) = self.line {
            write!(formatter, " line {line}:")?;
        }
        write!(formatter, " {}", self.message)
    }
}

impl std::error::Error for KanbanError {}

// ─── 状态与优先级 ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Pending,
    Ready,
    Running,
    Blocked,
    Verifying,
    Failed,
    Done,
    Cancelled,
}

impl TaskStatus {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }

    #[must_use]
    pub const fn allowed_next(self) -> &'static [Self] {
        match self {
            Self::Pending => &[Self::Ready, Self::Cancelled],
            Self::Ready => &[Self::Running, Self::Pending, Self::Blocked, Self::Cancelled],
            Self::Running => &[
                Self::Verifying,
                Self::Blocked,
                Self::Failed,
                Self::Cancelled,
            ],
            Self::Blocked => &[Self::Ready, Self::Failed, Self::Cancelled],
            Self::Verifying => &[Self::Done, Self::Failed, Self::Running],
            Self::Failed => &[Self::Ready, Self::Cancelled],
            Self::Done | Self::Cancelled => &[],
        }
    }

    #[must_use]
    pub fn can_transition_to(self, next: Self) -> bool {
        self == next || self.allowed_next().contains(&next)
    }

    /// `reason` 只在阻塞/失败/取消状态保留（设计 §3 强制校验 12）。
    #[must_use]
    pub const fn retains_reason(self) -> bool {
        matches!(self, Self::Blocked | Self::Failed | Self::Cancelled)
    }

    /// 依赖只在进入执行/验收或终态后冻结；failed 可替换依赖后回到 ready。
    #[must_use]
    pub const fn dependencies_mutable(self) -> bool {
        matches!(
            self,
            Self::Pending | Self::Ready | Self::Blocked | Self::Failed
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    #[default]
    Pending,
    InProgress,
    Done,
    Skipped,
}

impl ItemStatus {
    #[must_use]
    pub const fn allowed_next(self) -> &'static [Self] {
        match self {
            Self::Pending => &[Self::InProgress, Self::Done, Self::Skipped],
            Self::InProgress => &[Self::Done, Self::Skipped, Self::Pending],
            Self::Done | Self::Skipped => &[Self::Pending],
        }
    }

    #[must_use]
    pub fn can_transition_to(self, next: Self) -> bool {
        self == next || self.allowed_next().contains(&next)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum Priority {
    P0,
    P1,
    #[default]
    P2,
    P3,
}

impl Priority {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "P0",
            Self::P1 => "P1",
            Self::P2 => "P2",
            Self::P3 => "P3",
        }
    }

    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::P0 => 0,
            Self::P1 => 1,
            Self::P2 => 2,
            Self::P3 => 3,
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::str::FromStr for Priority {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "P0" => Ok(Self::P0),
            "P1" => Ok(Self::P1),
            "P2" => Ok(Self::P2),
            "P3" => Ok(Self::P3),
            other => Err(format!("priority must be one of P0, P1, P2, P3: {other}")),
        }
    }
}

// ─── 双层模型 ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    pub priority: Priority,
    pub created: String,
    pub updated: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub items: Vec<Item>,
}

impl Task {
    /// 只检查当前尝试的回执结构，不能证明线程存活或核验者身份。
    pub(crate) fn receipt_error_for(&self, status: TaskStatus) -> Option<&'static str> {
        use TaskStatus::{Done, Running, Verifying};
        if matches!(status, Running | Verifying | Done)
            && (self.executor_task_id.is_none() || self.child_thread_id.is_none())
        {
            return Some("requires executor_task_id and child_thread_id");
        }
        if matches!(status, Verifying | Done) {
            if self.verifier_task_id.is_none() {
                return Some("requires verifier_task_id");
            }
            if self.verifier_task_id == self.executor_task_id {
                return Some("verifier_task_id must differ from executor_task_id");
            }
        }
        None
    }

    pub(crate) fn stale_dispatch(&self) -> bool {
        matches!(self.status, TaskStatus::Running | TaskStatus::Verifying)
            && self.receipt_error_for(self.status).is_some()
    }

    #[must_use]
    pub fn has_acceptance(&self) -> bool {
        !self.items.is_empty()
    }

    /// 完成条件：所有 item 为 done/skipped，且至少一个 done（设计 §3 强制校验 4）。
    #[must_use]
    pub fn acceptance_complete(&self) -> bool {
        let mut any_done = false;
        for item in &self.items {
            match item.status {
                ItemStatus::Done => any_done = true,
                ItemStatus::Skipped => {}
                ItemStatus::Pending | ItemStatus::InProgress => return false,
            }
        }
        any_done
    }

    /// 未完成的依赖 task id（保持依赖声明顺序）；只有 done 的 task 满足依赖。
    #[must_use]
    pub fn blocked_by(&self, board: &[Task]) -> Vec<String> {
        if self.depends_on.is_empty() {
            return Vec::new();
        }
        self.blocked_by_in(&completed_task_ids(board))
    }

    pub(crate) fn blocked_by_in(&self, done: &HashSet<&str>) -> Vec<String> {
        self.depends_on
            .iter()
            .filter(|dependency| !done.contains(dependency.as_str()))
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn item(&self, item_id: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.id == item_id)
    }

    #[must_use]
    pub fn item_index(&self, item_id: &str) -> Option<usize> {
        self.items.iter().position(|item| item.id == item_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub text: String,
    pub status: ItemStatus,
}

// ─── id ────────────────────────────────────────────────────────────────────────

/// 整板投影按完成状态构建一次，避免每条依赖都线性扫描任务列表。
#[must_use]
pub fn completed_task_ids(tasks: &[Task]) -> HashSet<&str> {
    tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Done)
        .map(|task| task.id.as_str())
        .collect()
}

/// 唯一列表顺序：priority → created → id（稳定排序）。
#[must_use]
pub fn task_order(left: &Task, right: &Task) -> std::cmp::Ordering {
    left.priority
        .rank()
        .cmp(&right.priority.rank())
        .then_with(|| left.created.cmp(&right.created))
        .then_with(|| left.id.cmp(&right.id))
}

pub fn sort_tasks(tasks: &mut [Task]) {
    tasks.sort_by(task_order);
}

#[must_use]
pub fn new_task_id() -> String {
    format!("{TASK_ID_PREFIX}{}", Uuid::now_v7())
}

#[must_use]
pub fn new_item_id() -> String {
    format!("{ITEM_ID_PREFIX}{}", Uuid::now_v7())
}

pub fn validate_task_id(id: &str) -> Result<(), String> {
    validate_prefixed_id(id, TASK_ID_PREFIX, "task")
}

pub fn validate_item_id(id: &str) -> Result<(), String> {
    validate_prefixed_id(id, ITEM_ID_PREFIX, "item")
}

/// 固定前缀 + canonical UUIDv7 形状；路径分隔符会因形状校验被拒绝。
fn validate_prefixed_id(id: &str, prefix: &str, kind: &str) -> Result<(), String> {
    let Some(raw) = id.strip_prefix(prefix) else {
        return Err(format!("{kind} id must start with '{prefix}': {id}"));
    };
    if raw.len() != 36 {
        return Err(format!("{kind} id must contain a canonical UUIDv7: {id}"));
    }
    let parsed =
        Uuid::parse_str(raw).map_err(|_| format!("{kind} id contains an invalid UUID: {id}"))?;
    if parsed.get_version_num() != 7 {
        return Err(format!("{kind} id must use a UUIDv7: {id}"));
    }
    if parsed.to_string() != raw {
        return Err(format!(
            "{kind} id must use a lowercase hyphenated UUIDv7: {id}"
        ));
    }
    Ok(())
}

// ─── 时间与文本规范化 ──────────────────────────────────────────────────────────

pub fn validate_timestamp(value: &str) -> Result<(), String> {
    let parsed = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|error| format!("timestamp must be RFC3339: {value} ({error})"))?;
    if parsed.offset().local_minus_utc() != 0 {
        return Err(format!("timestamp must be UTC (RFC3339 +00:00): {value}"));
    }
    Ok(())
}

/// 单行字段规范化：换行折叠为空格并去除首尾空白（设计 §4 语法规则 7）。
#[must_use]
pub fn single_line(value: &str) -> String {
    value.replace(['\r', '\n'], " ").trim().to_string()
}

/// Notes 规范化：统一换行、去掉首尾空行；只有空白时返回 `None`。
#[must_use]
pub fn normalize_notes(value: &str) -> Option<String> {
    let normalized = value.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let start = lines.iter().position(|line| !line.trim().is_empty())?;
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .unwrap_or(start);
    Some(lines[start..=end].join("\n"))
}

/// Parser 与 writer 共用 H2 判定；Notes 中出现即视为结构破坏。
#[must_use]
pub fn is_h2_line(line: &str) -> bool {
    line == "##" || line.starts_with("## ")
}

#[must_use]
pub fn is_h2_like(line: &str) -> bool {
    let line = line.trim();
    line == "##" || line.starts_with("## ")
}

#[must_use]
pub fn notes_contains_h2(notes: &str) -> bool {
    // Notes 内容不参与结构解析，但缩进 H2 仍会被 Markdown 渲染器当成标题；
    // 读写两端都按 `is_h2_like` 拒绝。
    notes.lines().any(is_h2_like)
}

// ─── 结构校验与依赖图 ──────────────────────────────────────────────────────────

/// 单个 task 的结构校验：id、标题、时间、item 与 Notes；不检查跨文件依赖存在性/环。
pub fn validate_task_structure(task: &Task) -> Result<(), KanbanError> {
    validate_task_id(&task.id).map_err(KanbanError::invalid_argument)?;
    if single_line(&task.title).is_empty() {
        return Err(KanbanError::invalid_argument(format!(
            "task {} title must not be empty",
            task.id
        )));
    }
    validate_timestamp(&task.created).map_err(KanbanError::invalid_argument)?;
    validate_timestamp(&task.updated).map_err(KanbanError::invalid_argument)?;
    if let Some(notes) = &task.notes {
        if notes_contains_h2(notes) {
            return Err(KanbanError::invalid_argument(format!(
                "task {} notes must not contain an H2 heading",
                task.id
            )));
        }
    }
    let mut item_ids = HashSet::new();
    for item in &task.items {
        validate_item_id(&item.id).map_err(KanbanError::invalid_argument)?;
        if !item_ids.insert(item.id.as_str()) {
            return Err(KanbanError::invalid_argument(format!(
                "task {} has duplicate item id '{}'",
                task.id, item.id
            )));
        }
        if single_line(&item.text).is_empty() {
            return Err(KanbanError::invalid_argument(format!(
                "item {} text must not be empty",
                item.id
            )));
        }
    }
    let mut seen_dependencies = HashSet::new();
    for dependency in &task.depends_on {
        validate_task_id(dependency).map_err(KanbanError::invalid_argument)?;
        if dependency == &task.id {
            return Err(KanbanError::dependency_cycle(format!(
                "task {} cannot depend on itself",
                task.id
            )));
        }
        if !seen_dependencies.insert(dependency.as_str()) {
            return Err(KanbanError::invalid_argument(format!(
                "task {} declares dependency {} more than once",
                task.id, dependency
            )));
        }
    }
    Ok(())
}

/// 写入与整板读取前的完整结构校验：逐 task 结构、跨文件依赖存在性与全局环检测。
pub fn validate_board(tasks: &[Task]) -> Result<(), KanbanError> {
    let mut task_ids = HashSet::new();
    for task in tasks {
        validate_task_structure(task)?;
        if !task_ids.insert(task.id.as_str()) {
            return Err(KanbanError::invalid_argument(format!(
                "duplicate task id '{}'",
                task.id
            )));
        }
    }
    for task in tasks {
        for dependency in &task.depends_on {
            if !task_ids.contains(dependency.as_str()) {
                return Err(KanbanError::dependency_unmet(format!(
                    "task {} depends on unknown task {}",
                    task.id, dependency
                )));
            }
        }
    }
    if let Some(cycle) = find_dependency_cycle(tasks) {
        return Err(KanbanError::dependency_cycle(format!(
            "dependency cycle: {}",
            cycle.join(" -> ")
        )));
    }
    Ok(())
}

/// 返回一个依赖环路径（首尾同 id）；无环返回 `None`。
#[must_use]
pub fn find_dependency_cycle(tasks: &[Task]) -> Option<Vec<String>> {
    let index: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(index, task)| (task.id.as_str(), index))
        .collect();
    // 显式栈记录节点和下一条待访问的边。长依赖链不能耗尽调用栈。
    let mut marks = vec![0_u8; tasks.len()];
    let mut stack = Vec::new();
    for root in 0..tasks.len() {
        if marks[root] != 0 {
            continue;
        }
        marks[root] = 1;
        stack.push((root, 0));
        while let Some((node, next)) = stack.last_mut() {
            let Some(dependency) = tasks[*node].depends_on.get(*next) else {
                marks[*node] = 2;
                stack.pop();
                continue;
            };
            *next += 1;
            let Some(&child) = index.get(dependency.as_str()) else {
                continue; // 缺失引用由结构校验独立报告。
            };
            match marks[child] {
                0 => {
                    marks[child] = 1;
                    stack.push((child, 0));
                }
                1 => {
                    let mut cycle: Vec<_> = stack
                        .iter()
                        .skip_while(|(node, _)| *node != child)
                        .map(|(node, _)| tasks[*node].id.clone())
                        .collect();
                    cycle.push(dependency.clone());
                    return Some(cycle);
                }
                _ => {}
            }
        }
    }
    None
}

// ─── status 文本（Markdown parser 与错误信息共用）────────────────────────────

impl TaskStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Verifying => "verifying",
            Self::Failed => "failed",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "pending" => Ok(Self::Pending),
            "ready" => Ok(Self::Ready),
            "running" => Ok(Self::Running),
            "blocked" => Ok(Self::Blocked),
            "verifying" => Ok(Self::Verifying),
            "failed" => Ok(Self::Failed),
            "done" => Ok(Self::Done),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!(
                "task status must be pending, ready, running, blocked, verifying, failed, done or cancelled: {other}"
            )),
        }
    }
}

impl ItemStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "pending" => Ok(Self::Pending),
            "in_progress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            "skipped" => Ok(Self::Skipped),
            other => Err(format!(
                "item status must be pending, in_progress, done or skipped: {other}"
            )),
        }
    }

    /// Markdown checkbox 标记（设计 §4 语法规则 4）。
    #[must_use]
    pub const fn checkbox(self) -> &'static str {
        match self {
            Self::Pending => " ",
            Self::InProgress => "~",
            Self::Done => "x",
            Self::Skipped => "-",
        }
    }

    pub fn from_checkbox(marker: &str) -> Result<Self, String> {
        match marker {
            " " => Ok(Self::Pending),
            "~" => Ok(Self::InProgress),
            "x" => Ok(Self::Done),
            "-" => Ok(Self::Skipped),
            other => Err(format!("unknown acceptance checkbox marker '[{other}]'")),
        }
    }
}
