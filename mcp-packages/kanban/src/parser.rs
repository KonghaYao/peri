//! 严格 Markdown parser / writer（设计 §4）。
//!
//! 读取不做自动修复：未知字段、未知 H2/H3、重复 item id、自依赖与重复依赖都返回
//! 带文件路径与行号的错误；跨文件依赖存在性与依赖环由整板校验报告。写入只生成
//! parser 能重新读取的规范文本。

use std::collections::HashSet;
use std::path::Path;

use crate::types::{
    is_h2_like, is_h2_line, normalize_notes, notes_contains_h2, single_line, validate_item_id,
    validate_task_id, validate_task_structure, validate_timestamp, Item, ItemStatus, KanbanError,
    Priority, Task, TaskStatus,
};

const TASK_HEADER: &str = "# Task: ";
const ACCEPTANCE_HEADER: &str = "### Acceptance";
const NOTES_HEADER: &str = "### Notes";

/// 从内存文本解析（无文件上下文）。
pub fn parse_task(content: &str) -> Result<Task, KanbanError> {
    parse_inner(content, None)
}

/// 从文件文本解析：错误携带路径与行号。
pub fn parse_task_at(path: &Path, content: &str) -> Result<Task, KanbanError> {
    parse_inner(content, Some(path))
}

/// 写入规范 Markdown。结构不合法时拒绝生成无法回读的文本。
pub fn render_task(task: &Task) -> Result<String, KanbanError> {
    validate_task_structure(task)?;

    let mut out = String::new();
    out.push_str(TASK_HEADER);
    out.push_str(&single_line(&task.title));
    out.push_str("\n\n");
    out.push_str(&format!("- id: {}\n", task.id));
    out.push_str(&format!("- status: {}\n", task.status.as_str()));
    out.push_str(&format!("- priority: {}\n", task.priority.as_str()));
    out.push_str(&format!("- created: {}\n", task.created));
    out.push_str(&format!("- updated: {}\n", task.updated));
    push_optional_metadata(&mut out, "owner_session", task.owner_session.as_deref());
    push_optional_metadata(&mut out, "assignee", task.assignee.as_deref());
    out.push_str("- depends_on:");
    if !task.depends_on.is_empty() {
        out.push(' ');
        out.push_str(&task.depends_on.join(", "));
    }
    out.push('\n');
    out.push_str(&format!("- attempts: {}\n", task.attempts));
    push_optional_metadata(
        &mut out,
        "executor_task_id",
        task.executor_task_id.as_deref(),
    );
    push_optional_metadata(&mut out, "child_thread_id", task.child_thread_id.as_deref());
    push_optional_metadata(
        &mut out,
        "verifier_task_id",
        task.verifier_task_id.as_deref(),
    );
    push_optional_metadata(&mut out, "result", task.result.as_deref());
    push_optional_metadata(&mut out, "reason", task.reason.as_deref());
    push_optional_metadata(&mut out, "description", task.description.as_deref());

    if !task.items.is_empty() {
        out.push('\n');
        out.push_str(ACCEPTANCE_HEADER);
        out.push_str("\n\n");
        for item in &task.items {
            out.push_str("- [");
            out.push_str(item.status.checkbox());
            out.push_str("] ");
            out.push_str(&item.id);
            out.push(' ');
            out.push_str(&single_line(&item.text));
            out.push('\n');
        }
    }

    if let Some(notes) = task.notes.as_deref().and_then(normalize_notes) {
        if notes_contains_h2(&notes) {
            return Err(KanbanError::invalid_argument(format!(
                "task {} notes must not contain an H2 heading",
                task.id
            )));
        }
        out.push('\n');
        out.push_str(NOTES_HEADER);
        out.push_str("\n\n");
        out.push_str(&notes);
        out.push('\n');
    }
    Ok(out)
}

fn push_optional_metadata(out: &mut String, key: &str, value: Option<&str>) {
    let Some(value) = value else {
        return;
    };
    let value = single_line(value);
    if !value.is_empty() {
        out.push_str("- ");
        out.push_str(key);
        out.push_str(": ");
        out.push_str(&value);
        out.push('\n');
    }
}

// ─── parser ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    TaskMeta,
    Acceptance,
    Notes,
}

struct TaskDraft {
    header_line: usize,
    title: String,
    id: Option<String>,
    status: Option<TaskStatus>,
    priority: Option<Priority>,
    created: Option<String>,
    updated: Option<String>,
    owner_session: Option<String>,
    assignee: Option<String>,
    depends_on: Vec<String>,
    depends_line: Option<usize>,
    attempts: Option<u32>,
    executor_task_id: Option<String>,
    child_thread_id: Option<String>,
    verifier_task_id: Option<String>,
    result: Option<String>,
    reason: Option<String>,
    description: Option<String>,
    items: Vec<Item>,
    notes: Vec<String>,
    acceptance_seen: bool,
    notes_seen: bool,
    seen_keys: HashSet<String>,
}

struct Parser<'a> {
    source: Option<&'a Path>,
    lines: Vec<&'a str>,
    task: TaskDraft,
    section: Section,
    item_ids: HashSet<String>,
}

impl<'a> Parser<'a> {
    fn run(mut self) -> Result<Task, KanbanError> {
        let mut index = 1;
        while index < self.lines.len() {
            let line_number = index + 1;
            let text = self.lines[index];

            if self.section == Section::Notes {
                if is_h2_like(text) {
                    return Err(parse_error(
                        self.source,
                        line_number,
                        "notes must not contain an H2 heading",
                    ));
                }
                // Notes 是自由文本直到文件末尾；H3 在 Notes 中同样是自由文本。
                self.task.notes.push(text.to_string());
                index += 1;
                continue;
            }

            if is_h2_line(text) {
                return Err(parse_error(
                    self.source,
                    line_number,
                    format!("H2 heading is not allowed: '{text}'"),
                ));
            }

            if text.starts_with("### ") {
                match text {
                    ACCEPTANCE_HEADER => {
                        if self.task.acceptance_seen {
                            return Err(parse_error(
                                self.source,
                                line_number,
                                "duplicate '### Acceptance' section",
                            ));
                        }
                        self.task.acceptance_seen = true;
                        self.section = Section::Acceptance;
                    }
                    NOTES_HEADER => {
                        if self.task.notes_seen {
                            return Err(parse_error(
                                self.source,
                                line_number,
                                "duplicate '### Notes' section",
                            ));
                        }
                        self.task.notes_seen = true;
                        self.section = Section::Notes;
                    }
                    other => {
                        return Err(parse_error(
                            self.source,
                            line_number,
                            format!("unknown task section '{other}'"),
                        ));
                    }
                }
                index += 1;
                continue;
            }

            match self.section {
                Section::TaskMeta => {
                    if text.trim().is_empty() {
                        index += 1;
                        continue;
                    }
                    if text.starts_with('#') {
                        return Err(parse_error(
                            self.source,
                            line_number,
                            format!("unexpected heading in task metadata '{text}'"),
                        ));
                    }
                    let (key, value) = split_metadata(text)
                        .map_err(|message| parse_error(self.source, line_number, message))?;
                    self.apply_metadata(key, value, line_number)?;
                }
                Section::Acceptance => {
                    if text.trim().is_empty() {
                        index += 1;
                        continue;
                    }
                    self.apply_acceptance_line(text, line_number)?;
                }
                Section::Notes => unreachable!("notes are handled before section dispatch"),
            }
            index += 1;
        }

        self.finish_task()
    }

    fn apply_metadata(
        &mut self,
        key: &str,
        value: &str,
        line_number: usize,
    ) -> Result<(), KanbanError> {
        if !self.task.seen_keys.insert(key.to_string()) {
            return Err(parse_error(
                self.source,
                line_number,
                format!("duplicate task field '{key}'"),
            ));
        }
        match key {
            "id" => {
                validate_task_id(value)
                    .map_err(|message| parse_error(self.source, line_number, message))?;
                self.task.id = Some(value.to_string());
            }
            "status" => {
                self.task.status = Some(
                    TaskStatus::parse(value)
                        .map_err(|message| parse_error(self.source, line_number, message))?,
                );
            }
            "priority" => {
                self.task.priority = Some(
                    value
                        .parse::<Priority>()
                        .map_err(|message| parse_error(self.source, line_number, message))?,
                );
            }
            "created" => {
                validate_timestamp(value)
                    .map_err(|message| parse_error(self.source, line_number, message))?;
                self.task.created = Some(value.to_string());
            }
            "updated" => {
                validate_timestamp(value)
                    .map_err(|message| parse_error(self.source, line_number, message))?;
                self.task.updated = Some(value.to_string());
            }
            "owner_session" => {
                self.task.owner_session = non_empty(value);
            }
            "assignee" => {
                self.task.assignee = non_empty(value);
            }
            "depends_on" => {
                self.task.depends_line = Some(line_number);
                self.task.depends_on = parse_dependencies(value)
                    .map_err(|message| parse_error(self.source, line_number, message))?;
            }
            "attempts" => {
                self.task.attempts = Some(value.parse::<u32>().map_err(|_| {
                    parse_error(
                        self.source,
                        line_number,
                        format!("attempts must be an integer: {value}"),
                    )
                })?);
            }
            "executor_task_id" => {
                self.task.executor_task_id = non_empty(value);
            }
            "child_thread_id" => {
                self.task.child_thread_id = non_empty(value);
            }
            "verifier_task_id" => {
                self.task.verifier_task_id = non_empty(value);
            }
            "result" => {
                self.task.result = non_empty(value).map(|value| single_line(&value));
            }
            "reason" => {
                self.task.reason = non_empty(value).map(|value| single_line(&value));
            }
            "description" => {
                self.task.description = non_empty(value).map(|value| single_line(&value));
            }
            other => {
                return Err(parse_error(
                    self.source,
                    line_number,
                    format!("unknown task field '{other}'"),
                ));
            }
        }
        Ok(())
    }

    fn apply_acceptance_line(&mut self, text: &str, line_number: usize) -> Result<(), KanbanError> {
        let Some(rest) = text.strip_prefix("- [") else {
            return Err(parse_error(
                self.source,
                line_number,
                format!("'### Acceptance' only allows checkbox items: '{text}'"),
            ));
        };
        let Some(close) = rest.find(']') else {
            return Err(parse_error(
                self.source,
                line_number,
                "acceptance checkbox is missing ']'",
            ));
        };
        let marker = &rest[..close];
        let status = ItemStatus::from_checkbox(marker)
            .map_err(|message| parse_error(self.source, line_number, message))?;
        let after = &rest[close + 1..];
        let Some(after) = after.strip_prefix(' ') else {
            return Err(parse_error(
                self.source,
                line_number,
                "acceptance checkbox must be followed by ' <item-id> <text>'",
            ));
        };
        let after = after.trim();
        let Some((id, text)) = after.split_once(' ') else {
            return Err(parse_error(
                self.source,
                line_number,
                "acceptance item requires '<item-id> <text>'",
            ));
        };
        let id = id.trim();
        let text = text.trim();
        validate_item_id(id).map_err(|message| parse_error(self.source, line_number, message))?;
        if text.is_empty() {
            return Err(parse_error(
                self.source,
                line_number,
                "acceptance item text must not be empty",
            ));
        }
        if !self.item_ids.insert(id.to_string()) {
            return Err(parse_error(
                self.source,
                line_number,
                format!("duplicate item id '{id}'"),
            ));
        }
        self.task.items.push(Item {
            id: id.to_string(),
            text: text.to_string(),
            status,
        });
        Ok(())
    }

    fn finish_task(self) -> Result<Task, KanbanError> {
        let draft = self.task;
        let id = draft.id.ok_or_else(|| {
            parse_error(
                self.source,
                draft.header_line,
                "task is missing required field 'id'",
            )
        })?;
        let status = draft.status.ok_or_else(|| {
            parse_error(
                self.source,
                draft.header_line,
                "task is missing required field 'status'",
            )
        })?;
        let created = draft.created.ok_or_else(|| {
            parse_error(
                self.source,
                draft.header_line,
                "task is missing required field 'created'",
            )
        })?;
        let updated = draft.updated.ok_or_else(|| {
            parse_error(
                self.source,
                draft.header_line,
                "task is missing required field 'updated'",
            )
        })?;

        let depends_line = draft.depends_line.unwrap_or(draft.header_line);
        let mut dependencies_seen: HashSet<&str> = HashSet::new();
        for dependency in &draft.depends_on {
            validate_task_id(dependency)
                .map_err(|message| parse_error(self.source, depends_line, message))?;
            if dependency == &id {
                return Err(KanbanError::dependency_cycle_at(
                    self.source,
                    depends_line,
                    format!("task {id} cannot depend on itself"),
                ));
            }
            if !dependencies_seen.insert(dependency.as_str()) {
                return Err(parse_error(
                    self.source,
                    depends_line,
                    format!("task {id} declares dependency {dependency} more than once"),
                ));
            }
        }

        let notes = if draft.notes.is_empty() {
            None
        } else {
            normalize_notes(&draft.notes.join("\n"))
        };

        Ok(Task {
            id,
            title: draft.title,
            status,
            priority: draft.priority.unwrap_or_default(),
            created,
            updated,
            owner_session: draft.owner_session,
            assignee: draft.assignee,
            depends_on: draft.depends_on,
            attempts: draft.attempts.unwrap_or(0),
            executor_task_id: draft.executor_task_id,
            child_thread_id: draft.child_thread_id,
            verifier_task_id: draft.verifier_task_id,
            result: draft.result,
            reason: draft.reason,
            description: draft.description,
            notes,
            items: draft.items,
        })
    }
}

impl TaskDraft {
    fn new(title: String, header_line: usize) -> Self {
        Self {
            header_line,
            title,
            id: None,
            status: None,
            priority: None,
            created: None,
            updated: None,
            owner_session: None,
            assignee: None,
            depends_on: Vec::new(),
            depends_line: None,
            attempts: None,
            executor_task_id: None,
            child_thread_id: None,
            verifier_task_id: None,
            result: None,
            reason: None,
            description: None,
            items: Vec::new(),
            notes: Vec::new(),
            acceptance_seen: false,
            notes_seen: false,
            seen_keys: HashSet::new(),
        }
    }
}

fn parse_error(source: Option<&Path>, line: usize, message: impl Into<String>) -> KanbanError {
    KanbanError::parse(source, line, message)
}

fn parse_inner(content: &str, source: Option<&Path>) -> Result<Task, KanbanError> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let first = lines.first().copied().unwrap_or_default();
    let Some(title) = first.strip_prefix(TASK_HEADER) else {
        return Err(KanbanError::parse(
            source,
            1,
            "first line must be '# Task: <title>'",
        ));
    };
    let title = title.trim();
    if title.is_empty() {
        return Err(KanbanError::parse(
            source,
            1,
            "task title must not be empty",
        ));
    }

    let parser = Parser {
        source,
        lines,
        task: TaskDraft::new(title.to_string(), 1),
        section: Section::TaskMeta,
        item_ids: HashSet::new(),
    };
    parser.run()
}

fn split_metadata(text: &str) -> Result<(&str, &str), String> {
    let Some(rest) = text.strip_prefix("- ") else {
        return Err(format!(
            "expected metadata line '- <key>: <value>': '{text}'"
        ));
    };
    let Some((key, value)) = rest.split_once(':') else {
        return Err(format!("metadata line is missing ':': '{text}'"));
    };
    let key = key.trim();
    if key.is_empty() || key.chars().any(char::is_whitespace) {
        return Err(format!("invalid metadata field name: '{key}'"));
    }
    Ok((key, value.trim()))
}

fn parse_dependencies(value: &str) -> Result<Vec<String>, String> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut dependencies = Vec::new();
    for part in value.split(',') {
        let dependency = part.trim();
        if dependency.is_empty() {
            return Err(format!("empty task id in depends_on: '{value}'"));
        }
        dependencies.push(dependency.to_string());
    }
    Ok(dependencies)
}

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}
