//! 严格 Markdown parser / writer（设计 §4）。
//!
//! 读取不做自动修复：未知字段、未知 H2/H3、重复 id、悬空依赖与依赖环都返回带
//! 文件路径与行号的错误。写入只生成 parser 能重新读取的规范文本。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::kanban::types::{
    find_dependency_cycle, is_h2_like, is_h2_line, normalize_notes, notes_contains_h2, single_line,
    validate_goal_id, validate_goal_structure, validate_item_id, validate_task_id,
    validate_timestamp, Goal, GoalStatus, Item, ItemStatus, KanbanError, Priority, Task,
    TaskStatus,
};

const GOAL_HEADER: &str = "# Goal: ";
const TASK_HEADER: &str = "## Task: ";
const ACCEPTANCE_HEADER: &str = "### Acceptance";
const NOTES_HEADER: &str = "### Notes";

/// 从内存文本解析（无文件上下文）。
pub fn parse_goal(content: &str) -> Result<Goal, KanbanError> {
    parse_inner(content, None)
}

/// 从文件文本解析：错误携带路径与行号。
pub fn parse_goal_at(path: &Path, content: &str) -> Result<Goal, KanbanError> {
    parse_inner(content, Some(path))
}

/// 写入规范 Markdown。结构不合法时拒绝生成无法回读的文本。
pub fn render_goal(goal: &Goal) -> Result<String, KanbanError> {
    validate_goal_structure(goal)?;

    let mut out = String::new();
    out.push_str(GOAL_HEADER);
    out.push_str(&single_line(&goal.title));
    out.push_str("\n\n");
    out.push_str(&format!("- version: {}\n", goal.version));
    out.push_str(&format!("- id: {}\n", goal.id));
    out.push_str(&format!("- status: {}\n", goal.status.as_str()));
    out.push_str(&format!("- priority: {}\n", goal.priority.as_str()));
    out.push_str(&format!("- created: {}\n", goal.created));
    out.push_str(&format!("- updated: {}\n", goal.updated));
    push_optional_metadata(&mut out, "owner_session", goal.owner_session.as_deref());
    push_optional_metadata(&mut out, "description", goal.description.as_deref());

    for task in &goal.tasks {
        out.push('\n');
        out.push_str(TASK_HEADER);
        out.push_str(&single_line(&task.title));
        out.push_str("\n\n");
        out.push_str(&format!("- id: {}\n", task.id));
        out.push_str(&format!("- status: {}\n", task.status.as_str()));
        out.push_str(&format!("- priority: {}\n", task.priority.as_str()));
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
    GoalMeta,
    TaskMeta,
    Acceptance,
    Notes,
}

struct GoalDraft {
    title: String,
    version: Option<u32>,
    version_line: Option<usize>,
    id: Option<String>,
    status: Option<GoalStatus>,
    priority: Option<Priority>,
    created: Option<String>,
    updated: Option<String>,
    owner_session: Option<String>,
    description: Option<String>,
    seen_keys: HashSet<String>,
    tasks: Vec<Task>,
}

struct TaskDraft {
    header_line: usize,
    title: String,
    id: Option<String>,
    id_line: Option<usize>,
    status: Option<TaskStatus>,
    priority: Option<Priority>,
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
    goal: GoalDraft,
    task: Option<TaskDraft>,
    section: Section,
    seen_ids: HashSet<String>,
    task_lines: HashMap<String, usize>,
    dependency_lines: HashMap<String, usize>,
}

impl<'a> Parser<'a> {
    fn run(mut self) -> Result<Goal, KanbanError> {
        let mut index = 1;
        while index < self.lines.len() {
            let line_number = index + 1;
            let text = self.lines[index];

            if self.section == Section::Notes {
                if !is_h2_line(text) {
                    if is_h2_like(text) {
                        return Err(parse_error(
                            self.source,
                            line_number,
                            "notes must not contain an H2 heading",
                        ));
                    }
                    if let Some(task) = self.task.as_mut() {
                        task.notes.push(text.to_string());
                        index += 1;
                        continue;
                    }
                    return Err(parse_error(
                        self.source,
                        line_number,
                        "notes section outside a task",
                    ));
                }
                // Notes 遇到下一个 H2 结束；H3 在 Notes 中是自由文本（设计 §4 规则 5）。
                self.section = Section::TaskMeta;
            }

            if is_h2_line(text) {
                self.finish_task()?;
                let Some(title) = text.strip_prefix(TASK_HEADER) else {
                    return Err(parse_error(
                        self.source,
                        line_number,
                        format!("unknown H2 heading '{text}'"),
                    ));
                };
                let title = title.trim();
                if title.is_empty() {
                    return Err(parse_error(
                        self.source,
                        line_number,
                        "task title must not be empty",
                    ));
                }
                self.task = Some(TaskDraft::new(title.to_string(), line_number));
                self.section = Section::TaskMeta;
                index += 1;
                continue;
            }

            if text.starts_with("### ") {
                let Some(task) = self.task.as_mut() else {
                    return Err(parse_error(
                        self.source,
                        line_number,
                        "H3 section outside a task",
                    ));
                };
                match text {
                    ACCEPTANCE_HEADER => {
                        if task.acceptance_seen {
                            return Err(parse_error(
                                self.source,
                                line_number,
                                "duplicate '### Acceptance' section",
                            ));
                        }
                        task.acceptance_seen = true;
                        self.section = Section::Acceptance;
                    }
                    NOTES_HEADER => {
                        if task.notes_seen {
                            return Err(parse_error(
                                self.source,
                                line_number,
                                "duplicate '### Notes' section",
                            ));
                        }
                        task.notes_seen = true;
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
                Section::GoalMeta | Section::TaskMeta => {
                    if text.trim().is_empty() {
                        index += 1;
                        continue;
                    }
                    if text.starts_with('#') {
                        let section = if self.task.is_some() {
                            "task metadata"
                        } else {
                            "goal metadata"
                        };
                        return Err(parse_error(
                            self.source,
                            line_number,
                            format!("unexpected heading in {section} '{text}'"),
                        ));
                    }
                    let (key, value) = split_metadata(text)
                        .map_err(|message| parse_error(self.source, line_number, message))?;
                    if self.task.is_some() {
                        self.apply_task_metadata(key, value, line_number)?;
                    } else {
                        self.apply_goal_metadata(key, value, line_number)?;
                    }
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

        self.finish_task()?;
        self.finish_goal()
    }

    fn apply_goal_metadata(
        &mut self,
        key: &str,
        value: &str,
        line_number: usize,
    ) -> Result<(), KanbanError> {
        if !self.goal.seen_keys.insert(key.to_string()) {
            return Err(parse_error(
                self.source,
                line_number,
                format!("duplicate goal field '{key}'"),
            ));
        }
        match key {
            "version" => {
                let version = value.parse::<u32>().map_err(|_| {
                    parse_error(
                        self.source,
                        line_number,
                        format!("goal version must be an integer: {value}"),
                    )
                })?;
                self.goal.version = Some(version);
                self.goal.version_line = Some(line_number);
            }
            "id" => {
                validate_goal_id(value)
                    .map_err(|message| parse_error(self.source, line_number, message))?;
                if !self.seen_ids.insert(value.to_string()) {
                    return Err(parse_error(
                        self.source,
                        line_number,
                        format!("duplicate id '{value}'"),
                    ));
                }
                self.goal.id = Some(value.to_string());
            }
            "status" => {
                self.goal.status = Some(
                    GoalStatus::parse(value)
                        .map_err(|message| parse_error(self.source, line_number, message))?,
                );
            }
            "priority" => {
                self.goal.priority = Some(
                    value
                        .parse::<Priority>()
                        .map_err(|message| parse_error(self.source, line_number, message))?,
                );
            }
            "created" => {
                validate_timestamp(value)
                    .map_err(|message| parse_error(self.source, line_number, message))?;
                self.goal.created = Some(value.to_string());
            }
            "updated" => {
                validate_timestamp(value)
                    .map_err(|message| parse_error(self.source, line_number, message))?;
                self.goal.updated = Some(value.to_string());
            }
            "owner_session" => {
                self.goal.owner_session = non_empty(value);
            }
            "description" => {
                self.goal.description = non_empty(value);
            }
            other => {
                return Err(parse_error(
                    self.source,
                    line_number,
                    format!("unknown goal field '{other}'"),
                ));
            }
        }
        Ok(())
    }

    fn apply_task_metadata(
        &mut self,
        key: &str,
        value: &str,
        line_number: usize,
    ) -> Result<(), KanbanError> {
        let task = self
            .task
            .as_mut()
            .expect("task metadata requires a current task");
        if !task.seen_keys.insert(key.to_string()) {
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
                task.id = Some(value.to_string());
                task.id_line = Some(line_number);
            }
            "status" => {
                task.status = Some(
                    TaskStatus::parse(value)
                        .map_err(|message| parse_error(self.source, line_number, message))?,
                );
            }
            "priority" => {
                task.priority = Some(
                    value
                        .parse::<Priority>()
                        .map_err(|message| parse_error(self.source, line_number, message))?,
                );
            }
            "assignee" => {
                task.assignee = non_empty(value);
            }
            "depends_on" => {
                task.depends_line = Some(line_number);
                task.depends_on = parse_dependencies(value)
                    .map_err(|message| parse_error(self.source, line_number, message))?;
            }
            "attempts" => {
                task.attempts = Some(value.parse::<u32>().map_err(|_| {
                    parse_error(
                        self.source,
                        line_number,
                        format!("attempts must be an integer: {value}"),
                    )
                })?);
            }
            "executor_task_id" => {
                task.executor_task_id = non_empty(value);
            }
            "child_thread_id" => {
                task.child_thread_id = non_empty(value);
            }
            "verifier_task_id" => {
                task.verifier_task_id = non_empty(value);
            }
            "result" => {
                task.result = non_empty(value).map(|value| single_line(&value));
            }
            "reason" => {
                task.reason = non_empty(value).map(|value| single_line(&value));
            }
            "description" => {
                task.description = non_empty(value).map(|value| single_line(&value));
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
        if !self.seen_ids.insert(id.to_string()) {
            return Err(parse_error(
                self.source,
                line_number,
                format!("duplicate id '{id}'"),
            ));
        }
        let task = self
            .task
            .as_mut()
            .expect("acceptance requires a current task");
        task.items.push(Item {
            id: id.to_string(),
            text: text.to_string(),
            status,
        });
        Ok(())
    }

    fn finish_task(&mut self) -> Result<(), KanbanError> {
        let Some(draft) = self.task.take() else {
            return Ok(());
        };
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
        let id_line = draft.id_line.unwrap_or(draft.header_line);
        if !self.seen_ids.insert(id.clone()) {
            return Err(parse_error(
                self.source,
                id_line,
                format!("duplicate id '{id}'"),
            ));
        }
        self.task_lines.insert(id.clone(), draft.header_line);
        if let Some(line) = draft.depends_line {
            self.dependency_lines.insert(id.clone(), line);
        }

        let notes = if draft.notes.is_empty() {
            None
        } else {
            normalize_notes(&draft.notes.join("\n"))
        };
        let task = Task {
            id,
            title: draft.title,
            status,
            priority: draft.priority.unwrap_or_default(),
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
        };
        self.goal.tasks.push(task);
        Ok(())
    }

    fn finish_goal(self) -> Result<Goal, KanbanError> {
        let version_line = self.goal.version_line.unwrap_or(1);
        let version = self.goal.version.ok_or_else(|| {
            parse_error(self.source, 1, "goal is missing required field 'version'")
        })?;
        if version != 1 {
            return Err(parse_error(
                self.source,
                version_line,
                format!("goal version must be 1, got {version}"),
            ));
        }
        let id = self
            .goal
            .id
            .ok_or_else(|| parse_error(self.source, 1, "goal is missing required field 'id'"))?;
        let status = self.goal.status.ok_or_else(|| {
            parse_error(self.source, 1, "goal is missing required field 'status'")
        })?;
        let created = self.goal.created.ok_or_else(|| {
            parse_error(self.source, 1, "goal is missing required field 'created'")
        })?;
        let updated = self.goal.updated.ok_or_else(|| {
            parse_error(self.source, 1, "goal is missing required field 'updated'")
        })?;

        let goal = Goal {
            version,
            title: self.goal.title,
            id,
            status,
            priority: self.goal.priority.unwrap_or_default(),
            created,
            updated,
            owner_session: self.goal.owner_session,
            description: self.goal.description,
            tasks: self.goal.tasks,
        };

        let task_ids: HashSet<&str> = goal.tasks.iter().map(|task| task.id.as_str()).collect();
        let mut dependencies_seen: HashSet<(&str, &str)> = HashSet::new();
        for task in &goal.tasks {
            let line = self
                .dependency_lines
                .get(&task.id)
                .copied()
                .unwrap_or_else(|| self.task_lines.get(&task.id).copied().unwrap_or(1));
            for dependency in &task.depends_on {
                validate_task_id(dependency)
                    .map_err(|message| parse_error(self.source, line, message))?;
                if dependency == &task.id {
                    return Err(KanbanError::dependency_cycle_at(
                        self.source,
                        line,
                        format!("task {} cannot depend on itself", task.id),
                    ));
                }
                if !task_ids.contains(dependency.as_str()) {
                    return Err(KanbanError::dependency_unmet_at(
                        self.source,
                        line,
                        format!("task {} depends on unknown task {}", task.id, dependency),
                    ));
                }
                if !dependencies_seen.insert((task.id.as_str(), dependency.as_str())) {
                    return Err(parse_error(
                        self.source,
                        line,
                        format!(
                            "task {} declares dependency {} more than once",
                            task.id, dependency
                        ),
                    ));
                }
            }
        }

        if let Some(cycle) = find_dependency_cycle(&goal) {
            let line = self.task_lines.get(&cycle[0]).copied().unwrap_or(1);
            return Err(KanbanError::dependency_cycle_at(
                self.source,
                line,
                format!("dependency cycle: {}", cycle.join(" -> ")),
            ));
        }
        Ok(goal)
    }
}

impl TaskDraft {
    fn new(title: String, header_line: usize) -> Self {
        Self {
            header_line,
            title,
            id: None,
            id_line: None,
            status: None,
            priority: None,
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

fn parse_inner(content: &str, source: Option<&Path>) -> Result<Goal, KanbanError> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let first = lines.first().copied().unwrap_or_default();
    let Some(title) = first.strip_prefix(GOAL_HEADER) else {
        return Err(KanbanError::parse(
            source,
            1,
            "first line must be '# Goal: <title>'",
        ));
    };
    let title = title.trim();
    if title.is_empty() {
        return Err(KanbanError::parse(
            source,
            1,
            "goal title must not be empty",
        ));
    }

    let parser = Parser {
        source,
        lines,
        goal: GoalDraft {
            title: title.to_string(),
            version: None,
            version_line: None,
            id: None,
            status: None,
            priority: None,
            created: None,
            updated: None,
            owner_session: None,
            description: None,
            seen_keys: HashSet::new(),
            tasks: Vec::new(),
        },
        task: None,
        section: Section::GoalMeta,
        seen_ids: HashSet::new(),
        task_lines: HashMap::new(),
        dependency_lines: HashMap::new(),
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
