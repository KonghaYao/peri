//! `Kanban` 工具的 action 实现；只维护看板状态，不分派、不验收。

use super::*;

/// 判断 `running` 请求是否只是重放 `Verifying` 尝试已绑定的执行回执。
///
/// 不变量：verifier 回执属于同一次执行。重放原 `running` 回执（executor/child
/// 与已绑定值一致）不表示新一轮执行，必须按同一次执行的幂等重放处理。
fn is_dispatch_receipt_replay(
    task: &Task,
    next: TaskStatus,
    executor: Option<&str>,
    child: Option<&str>,
) -> bool {
    if next != TaskStatus::Running || task.status != TaskStatus::Verifying {
        return false;
    }
    let (Some(executor), Some(child)) = (executor, child) else {
        return false;
    };
    let (Some(bound_executor), Some(bound_child)) = (&task.executor_task_id, &task.child_thread_id)
    else {
        return false;
    };
    clean_opt(executor.to_string()).as_ref() == Some(bound_executor)
        && clean_opt(child.to_string()).as_ref() == Some(bound_child)
}

/// 只在合法进入新执行或验证阶段时重绑对应回执。同阶段允许重放及补齐缺失引用。
fn bind_dispatch_receipts(
    task: &mut Task,
    next: TaskStatus,
    executor: Option<String>,
    child: Option<String>,
    verifier: Option<String>,
) -> Result<(), KanbanError> {
    if next != task.status {
        match next {
            TaskStatus::Running => {
                task.executor_task_id = None;
                task.child_thread_id = None;
                task.verifier_task_id = None;
            }
            TaskStatus::Verifying => task.verifier_task_id = None,
            _ => {}
        }
    }
    for (field, bound, supplied) in [
        ("executor_task_id", &mut task.executor_task_id, executor),
        ("child_thread_id", &mut task.child_thread_id, child),
        ("verifier_task_id", &mut task.verifier_task_id, verifier),
    ] {
        let Some(value) = supplied else { continue };
        let receipt = clean_opt(value);
        if bound.is_some() && *bound != receipt {
            return Err(KanbanError::invalid_transition(format!(
                "task {} already has a different {field}; re-read the task before dispatching",
                task.id
            )));
        }
        *bound = receipt;
    }
    if let Some(problem) = task.receipt_error_for(next) {
        return Err(KanbanError::invalid_transition(format!(
            "task {} {} {problem}",
            task.id,
            next.as_str()
        )));
    }
    Ok(())
}

/// 写锁内比较本次消息所属的尝试；不使用秒级时间戳，允许同轮并发更新不同项。
fn check_attempt(task: &Task, expected: Option<u32>) -> Result<(), KanbanError> {
    if let Some(attempt) = expected {
        if attempt != task.attempts {
            return Err(KanbanError::invalid_transition(format!(
                "task {} expected_attempts={attempt}, current attempts={}; reconcile the original dispatch before writing",
                task.id, task.attempts
            )));
        }
    }
    Ok(())
}

impl KanbanTool {
    pub(super) fn create_task(
        &self,
        args: CreateTaskArgs,
        session_id: Option<&str>,
    ) -> Result<String, KanbanError> {
        let title = require_title(args.title, "task title")?;
        let _operation = self.store.begin_write(&self.cancelled)?;
        let mut board = self.store.load_board()?;

        let mut id = new_task_id();
        for _ in 0..8 {
            if board.iter().all(|task| task.id != id) && !self.store.task_path(&id)?.exists() {
                break;
            }
            id = new_task_id();
        }
        let path = self.store.task_path(&id)?;
        if path.exists() || board.iter().any(|task| task.id == id) {
            return Err(KanbanError::new(
                KanbanErrorKind::IoError,
                "failed to allocate a unique task id",
            ));
        }

        let depends_on = match args.depends_on {
            Some(dependencies) => resolve_dependencies(&board, &id, dependencies)?,
            None => Vec::new(),
        };
        let notes = match args.notes {
            Some(notes) => clean_notes(notes)?,
            None => None,
        };
        let mut items = Vec::new();
        for text in args.acceptance.unwrap_or_default() {
            let text = require_item_text(text, "acceptance item text")?;
            let item_id = next_item_id(&items);
            items.push(Item {
                id: item_id,
                text,
                status: ItemStatus::Pending,
            });
        }

        let now = peri_time::now_utc_rfc3339();
        let task = Task {
            id,
            title,
            status: TaskStatus::Pending,
            priority: args.priority.unwrap_or_default(),
            created: now.clone(),
            updated: now,
            owner_session: session_id.map(str::to_string),
            assignee: clean_optional(args.assignee),
            depends_on,
            attempts: 0,
            executor_task_id: None,
            child_thread_id: None,
            verifier_task_id: None,
            result: None,
            reason: None,
            description: clean_optional(args.description),
            notes,
            items,
        };
        board.push(task);
        self.check_no_cycle(&board)?;
        let task = board.last().expect("task was just pushed").clone();
        self.save_task(&board, &task)?;

        let done = completed_task_ids(&board);
        Ok(to_json(json!({
            "updated": task.updated,
            "task": TaskView::new(&task, &done),
            "ready_candidates": ready_candidates(&board, &done),
            "path": self.path(&task)?,
        })))
    }

    pub(super) fn add_item(&self, args: AddItemArgs) -> Result<String, KanbanError> {
        validate_task_id(&args.task_id).map_err(KanbanError::invalid_argument)?;
        let _operation = self.store.begin_write(&self.cancelled)?;
        let mut board = self.store.load_board()?;
        let task_index = find_task_index(&board, &args.task_id)?;
        check_attempt(&board[task_index], args.expected_attempts)?;
        if board[task_index].status.is_terminal() {
            return Err(KanbanError::invalid_transition(format!(
                "task {} is {}; acceptance items are frozen",
                args.task_id,
                board[task_index].status.as_str()
            )));
        }
        let text = require_item_text(args.text, "acceptance item text")?;
        let item = Item {
            id: next_item_id(&board[task_index].items),
            text,
            status: args.status.unwrap_or_default(),
        };
        board[task_index].items.push(item.clone());
        board[task_index].updated = peri_time::now_utc_rfc3339();
        let task = board[task_index].clone();
        self.save_task(&board, &task)?;
        let done = completed_task_ids(&board);
        Ok(to_json(json!({
            "item": ItemView::new(&item),
            "updated": task.updated,
            "task": TaskView::new(&task, &done),
        })))
    }

    pub(super) fn update_task(&self, args: UpdateTaskArgs) -> Result<String, KanbanError> {
        validate_task_id(&args.task_id).map_err(KanbanError::invalid_argument)?;
        let _operation = self.store.begin_write(&self.cancelled)?;
        let mut board = self.store.load_board()?;
        let index = find_task_index(&board, &args.task_id)?;
        check_attempt(&board[index], args.expected_attempts)?;
        let current = board[index].status;
        let mut next = args.status.unwrap_or(current);
        if next != current && !current.can_transition_to(next) {
            return Err(task_transition_error(&board[index], next));
        }
        // 同回执重放保持原状态：不重开执行、不累计 attempts，也不清理 verifier 回执。
        // 真实重试必须携带新的 executor/child id，仍走下面的 Running 路径。
        if is_dispatch_receipt_replay(
            &board[index],
            next,
            args.executor_task_id.as_deref(),
            args.child_thread_id.as_deref(),
        ) {
            next = current;
        }

        // 旧卡允许省略 attempts（解析为 0），重绑之前也要检查既有回执。
        let prior = &board[index];
        let starting = next == TaskStatus::Running && next != current;
        let retry = starting
            && (prior.attempts > 0
                || current == TaskStatus::Verifying
                || prior.executor_task_id.is_some()
                || prior.child_thread_id.is_some()
                || prior.verifier_task_id.is_some());

        let replay = (next == current
            && (args.executor_task_id.is_some()
                || args.child_thread_id.is_some()
                || args.verifier_task_id.is_some()))
        .then(|| board[index].clone());
        bind_dispatch_receipts(
            &mut board[index],
            next,
            args.executor_task_id,
            args.child_thread_id,
            args.verifier_task_id,
        )?;

        let mut dependency_reset = false;
        if let Some(dependencies) = args.depends_on {
            if !current.dependencies_mutable() {
                return Err(KanbanError::invalid_transition(format!(
                    "task {} dependencies are frozen in {}",
                    args.task_id,
                    current.as_str()
                )));
            }
            let resolved = resolve_dependencies(&board, &args.task_id, dependencies)?;
            board[index].depends_on = resolved;
            self.check_no_cycle(&board)?;
            if current == TaskStatus::Ready {
                let unmet = board[index].blocked_by(&board);
                if !unmet.is_empty() {
                    if next == TaskStatus::Running {
                        return Err(KanbanError::dependency_unmet(format!(
                            "task {} dependencies are not done: {}",
                            args.task_id,
                            unmet.join(", ")
                        )));
                    }
                    if next == TaskStatus::Ready && args.status == Some(TaskStatus::Ready) {
                        return Err(KanbanError::dependency_unmet(format!(
                            "task {} dependencies are not done: {}",
                            args.task_id,
                            unmet.join(", ")
                        )));
                    }
                    if next == current {
                        next = TaskStatus::Pending;
                        dependency_reset = true;
                    }
                }
            }
        }

        {
            let task = &mut board[index];
            if let Some(title) = args.title {
                task.title = require_title(title, "task title")?;
            }
            if let Some(description) = args.description {
                task.description = clean_opt(description);
            }
            if let Some(priority) = args.priority {
                task.priority = priority;
            }
            if let Some(assignee) = args.assignee {
                task.assignee = clean_opt(assignee);
            }
            if let Some(notes) = args.notes {
                task.notes = clean_notes(notes)?;
            }
            if let Some(result) = args.result {
                task.result = clean_opt(result);
            }
            if let Some(reason) = args.reason {
                if !next.retains_reason() {
                    return Err(KanbanError::invalid_argument(format!(
                        "reason is only accepted for blocked/failed/cancelled tasks, not {}",
                        next.as_str()
                    )));
                }
                task.reason = clean_opt(reason);
            }
        }

        {
            let task = &board[index];
            if next != current {
                match next {
                    TaskStatus::Ready => {
                        if !task.has_acceptance() {
                            return Err(KanbanError::missing_acceptance(format!(
                                "task {} needs at least one acceptance item before ready",
                                task.id
                            )));
                        }
                        let unmet = task.blocked_by(&board);
                        if !unmet.is_empty() {
                            return Err(KanbanError::dependency_unmet(format!(
                                "task {} dependencies are not done: {}",
                                task.id,
                                unmet.join(", ")
                            )));
                        }
                    }
                    TaskStatus::Running => {
                        if !task.has_acceptance() {
                            return Err(KanbanError::missing_acceptance(format!(
                                "task {} needs at least one acceptance item before running",
                                task.id
                            )));
                        }
                        let unmet = task.blocked_by(&board);
                        if !unmet.is_empty() {
                            return Err(KanbanError::dependency_unmet(format!(
                                "task {} dependencies are not done: {}",
                                task.id,
                                unmet.join(", ")
                            )));
                        }
                    }
                    TaskStatus::Done => {
                        if !task.acceptance_complete() {
                            return Err(KanbanError::missing_acceptance(format!(
                                "task {} cannot be done until every item is done/skipped and at least one is done",
                                task.id
                            )));
                        }
                    }
                    TaskStatus::Blocked | TaskStatus::Failed | TaskStatus::Cancelled => {
                        if task.reason.is_none() {
                            return Err(KanbanError::invalid_transition(format!(
                                "task {} cannot enter {} without a reason",
                                task.id,
                                next.as_str()
                            )));
                        }
                    }
                    TaskStatus::Pending | TaskStatus::Verifying => {}
                }
            }
            if matches!(
                next,
                TaskStatus::Blocked | TaskStatus::Failed | TaskStatus::Cancelled
            ) && task.reason.is_none()
            {
                return Err(KanbanError::invalid_transition(format!(
                    "task {} is {} without a reason",
                    task.id,
                    next.as_str()
                )));
            }
        }

        {
            let task = &mut board[index];
            if !next.retains_reason() {
                task.reason = None;
            }
            // 重放已在入口归一化。新一轮不能沿用旧证明的验收或跳过决定。
            if starting {
                task.attempts = task.attempts.checked_add(1).ok_or_else(|| {
                    KanbanError::invalid_transition(format!("task {} attempts exhausted", task.id))
                })?;
            }
            if retry || (next == TaskStatus::Failed && current != next) {
                for item in &mut task.items {
                    item.status = ItemStatus::Pending;
                }
            }
            task.status = next;
        }
        let task = if replay.as_ref() != Some(&board[index]) {
            board[index].updated = peri_time::now_utc_rfc3339();
            let task = board[index].clone();
            self.save_task(&board, &task)?;
            task
        } else {
            board[index].clone()
        };

        let done = completed_task_ids(&board);
        Ok(to_json(json!({
            "updated": task.updated,
            "task": TaskView::new(&task, &done),
            "ready_candidates": ready_candidates(&board, &done),
            "auto_pending": dependency_reset,
            "path": self.path(&task)?,
        })))
    }

    pub(super) fn update_item(&self, args: UpdateItemArgs) -> Result<String, KanbanError> {
        validate_task_id(&args.task_id).map_err(KanbanError::invalid_argument)?;
        validate_item_id(&args.item_id).map_err(KanbanError::invalid_argument)?;
        let _operation = self.store.begin_write(&self.cancelled)?;
        let mut board = self.store.load_board()?;
        let task_index = find_task_index(&board, &args.task_id)?;
        check_attempt(&board[task_index], args.expected_attempts)?;
        if board[task_index].status.is_terminal() {
            return Err(KanbanError::invalid_transition(format!(
                "task {} is {}; acceptance items are frozen",
                args.task_id,
                board[task_index].status.as_str()
            )));
        }
        let item_index = board[task_index].item_index(&args.item_id).ok_or_else(|| {
            KanbanError::not_found(format!(
                "item {} does not exist in task {}",
                args.item_id, args.task_id
            ))
        })?;
        let current = board[task_index].items[item_index].status;
        let new_text = match args.text {
            Some(text) => Some(require_item_text(text, "acceptance item text")?),
            None => None,
        };
        let text_changed = new_text
            .as_deref()
            .is_some_and(|text| text != board[task_index].items[item_index].text);
        let next = match args.status {
            Some(status) => status,
            // 文本变化意味着旧验收结论不再成立；未显式指定状态时重开终态 item。
            None if text_changed && matches!(current, ItemStatus::Done | ItemStatus::Skipped) => {
                ItemStatus::Pending
            }
            None => current,
        };
        if next != current && !current.can_transition_to(next) {
            let allowed = current
                .allowed_next()
                .iter()
                .map(|status| status.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(KanbanError::invalid_transition(format!(
                "item {} is {}; cannot move to {}. Allowed: {}",
                args.item_id,
                current.as_str(),
                next.as_str(),
                allowed
            )));
        }
        if let Some(text) = new_text {
            board[task_index].items[item_index].text = text;
        }
        board[task_index].items[item_index].status = next;
        board[task_index].updated = peri_time::now_utc_rfc3339();
        let task = board[task_index].clone();
        self.save_task(&board, &task)?;
        let done = completed_task_ids(&board);
        let item = &task.items[item_index];
        Ok(to_json(json!({
            "item": ItemView::new(item),
            "updated": task.updated,
            "task": TaskView::new(&task, &done),
        })))
    }

    pub(super) fn get_task(&self, args: GetTaskArgs) -> Result<String, KanbanError> {
        validate_task_id(&args.task_id).map_err(KanbanError::invalid_argument)?;
        let _operation = self.operation_lock.lock();
        let board = self.store.load_board()?;
        let index = find_task_index(&board, &args.task_id)?;
        let done = completed_task_ids(&board);
        let task = &board[index];
        let view = args.view.unwrap_or_default();
        let response = match view {
            TaskViewKind::Summary => json!({ "task": TaskView::new(task, &done) }),
            TaskViewKind::Full => json!({ "task": TaskDetail::new(task, &done) }),
        };
        Ok(to_json(response))
    }

    pub(super) fn query(&self, args: QueryArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        // load_board 已按 priority → created → id 稳定排序。
        let board = self.store.load_board()?;
        let done = completed_task_ids(&board);

        let ready_only = args.ready_only.unwrap_or(false);
        let mut tasks = Vec::new();
        for task in &board {
            if let Some(status) = args.status {
                if task.status != status {
                    continue;
                }
            }
            if let Some(assignee) = &args.assignee {
                if task.assignee.as_deref() != Some(assignee.as_str()) {
                    continue;
                }
            }
            if ready_only && task.status != TaskStatus::Ready {
                continue;
            }
            tasks.push(TaskView::new(task, &done));
        }
        let total = tasks.len();
        Ok(to_json(json!({
            "tasks": tasks,
            "ready_candidates": ready_candidates(&board, &done),
            "total": total,
        })))
    }

    pub(super) fn check_no_cycle(&self, board: &[Task]) -> Result<(), KanbanError> {
        if let Some(cycle) = find_dependency_cycle(board) {
            return Err(KanbanError::dependency_cycle(format!(
                "dependency cycle: {}",
                cycle.join(" -> ")
            )));
        }
        Ok(())
    }

    pub(super) fn path(&self, task: &Task) -> Result<String, KanbanError> {
        Ok(self.store.task_path(&task.id)?.display().to_string())
    }
}
