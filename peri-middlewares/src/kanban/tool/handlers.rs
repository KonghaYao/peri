//! `Kanban` 工具的 action 实现；只维护看板状态，不分派、不验收。

use super::*;

impl KanbanTool {
    pub(super) fn create_goal(
        &self,
        args: CreateGoalArgs,
        session_id: Option<&str>,
    ) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let title = require_title(args.title, "goal title")?;
        let mut id = new_goal_id();
        for _ in 0..8 {
            if !self.store.goal_path(&id)?.exists() {
                break;
            }
            id = new_goal_id();
        }
        let path = self.store.goal_path(&id)?;
        if path.exists() {
            return Err(KanbanError::new(
                KanbanErrorKind::IoError,
                "failed to allocate a unique goal id",
            ));
        }

        let now = peri_time::now_utc_rfc3339();
        let goal = Goal {
            version: 1,
            title,
            id,
            status: GoalStatus::Active,
            priority: args.priority.unwrap_or_default(),
            created: now.clone(),
            updated: now,
            owner_session: session_id.map(str::to_string),
            description: clean_optional(args.description),
            tasks: Vec::new(),
        };
        self.save_goal(&goal)?;
        Ok(to_json(json!({
            "goal": GoalView::new(&goal),
            "path": path.display().to_string(),
        })))
    }

    pub(super) fn add_task(&self, args: AddTaskArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let mut goal = self.store.load_goal(&args.goal_id)?;
        if goal.status.is_terminal() {
            return Err(KanbanError::invalid_transition(format!(
                "goal {} is {} and cannot accept new tasks",
                goal.id,
                goal.status.as_str()
            )));
        }
        let title = require_title(args.title, "task title")?;
        let task_id = next_task_id(&goal);
        let depends_on = match args.depends_on {
            Some(dependencies) => resolve_dependencies(&goal, &task_id, dependencies)?,
            None => Vec::new(),
        };
        let notes = match args.notes {
            Some(notes) => clean_notes(notes)?,
            None => None,
        };

        let mut used_item_ids: HashSet<String> = goal
            .tasks
            .iter()
            .flat_map(|task| task.items.iter().map(|item| item.id.clone()))
            .collect();
        let mut items = Vec::new();
        for text in args.acceptance.unwrap_or_default() {
            let text = single_line(&text);
            if text.is_empty() {
                return Err(KanbanError::invalid_argument(
                    "acceptance item text must not be empty",
                ));
            }
            let item_id = loop {
                let candidate = new_item_id();
                if used_item_ids.insert(candidate.clone()) {
                    break candidate;
                }
            };
            items.push(Item {
                id: item_id,
                text,
                status: ItemStatus::Pending,
            });
        }

        let task = Task {
            id: task_id,
            title,
            status: TaskStatus::Pending,
            priority: args.priority.unwrap_or_default(),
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
        goal.tasks.push(task);
        self.check_no_cycle(&goal)?;
        goal.updated = peri_time::now_utc_rfc3339();
        self.save_goal(&goal)?;

        let task = goal.tasks.last().expect("task was just pushed");
        Ok(to_json(json!({
            "task": TaskView::new(&goal, task),
            "ready_candidates": ready_candidates(&goal),
            "path": self.path(&goal)?,
        })))
    }

    pub(super) fn add_item(&self, args: AddItemArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let mut goal = self.store.load_goal(&args.goal_id)?;
        let task_index = find_task_index(&goal, &args.task_id)?;
        if goal.tasks[task_index].status.is_terminal() {
            return Err(KanbanError::invalid_transition(format!(
                "task {} is {}; acceptance items are frozen",
                args.task_id,
                goal.tasks[task_index].status.as_str()
            )));
        }
        let text = single_line(&args.text);
        if text.is_empty() {
            return Err(KanbanError::invalid_argument(
                "acceptance item text must not be empty",
            ));
        }
        let item = Item {
            id: next_item_id(&goal),
            text,
            status: args.status.unwrap_or_default(),
        };
        goal.tasks[task_index].items.push(item.clone());
        goal.updated = peri_time::now_utc_rfc3339();
        self.save_goal(&goal)?;
        let task = &goal.tasks[task_index];
        Ok(to_json(json!({
            "item": ItemView::new(&item),
            "task": TaskView::new(&goal, task),
        })))
    }

    pub(super) fn update_goal(&self, args: UpdateGoalArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let mut goal = self.store.load_goal(&args.goal_id)?;
        if goal.status.is_terminal() {
            return Err(KanbanError::invalid_transition(format!(
                "goal {} is {} and is immutable",
                goal.id,
                goal.status.as_str()
            )));
        }
        if let Some(title) = args.title {
            goal.title = require_title(title, "goal title")?;
        }
        if let Some(description) = args.description {
            goal.description = clean_opt(description);
        }
        if let Some(priority) = args.priority {
            goal.priority = priority;
        }

        let mut cancelled_tasks = Vec::new();
        if let Some(status) = args.status {
            if !goal.status.can_transition_to(status) {
                return Err(goal_transition_error(&goal, status));
            }
            if args.reason.is_some() && status != GoalStatus::Cancelled {
                return Err(KanbanError::invalid_argument(
                    "reason is only accepted when cancelling a goal",
                ));
            }
            match status {
                GoalStatus::Done => {
                    let blockers = goal.completion_blockers();
                    if !blockers.is_empty() {
                        return Err(KanbanError::invalid_transition(format!(
                            "goal {} cannot be done: {}",
                            goal.id,
                            blockers.join("; ")
                        )));
                    }
                }
                GoalStatus::Cancelled => {
                    let reason = clean_opt(args.reason.unwrap_or_default()).ok_or_else(|| {
                        KanbanError::invalid_transition(format!(
                            "goal {} cannot be cancelled without a reason",
                            goal.id
                        ))
                    })?;
                    let running: Vec<String> = goal
                        .tasks
                        .iter()
                        .filter(|task| {
                            matches!(task.status, TaskStatus::Running | TaskStatus::Verifying)
                        })
                        .map(|task| task.id.clone())
                        .collect();
                    if !running.is_empty() {
                        return Err(KanbanError::invalid_transition(format!(
                            "goal {} cannot be cancelled while tasks are running/verifying: {}",
                            goal.id,
                            running.join(", ")
                        )));
                    }
                    for task in &mut goal.tasks {
                        if !task.status.is_terminal() {
                            task.status = TaskStatus::Cancelled;
                            task.reason = Some(reason.clone());
                            cancelled_tasks.push(task.id.clone());
                        }
                    }
                }
                GoalStatus::Active | GoalStatus::Paused => {
                    if args.reason.is_some() {
                        return Err(KanbanError::invalid_argument(
                            "reason is only accepted when cancelling a goal",
                        ));
                    }
                }
            }
            goal.status = status;
        } else if args.reason.is_some() {
            return Err(KanbanError::invalid_argument(
                "reason is only accepted when cancelling a goal",
            ));
        }

        goal.updated = peri_time::now_utc_rfc3339();
        self.save_goal(&goal)?;
        Ok(to_json(json!({
            "goal": GoalView::new(&goal),
            "cancelled_tasks": cancelled_tasks,
        })))
    }

    pub(super) fn update_task(&self, args: UpdateTaskArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let mut goal = self.store.load_goal(&args.goal_id)?;
        let index = find_task_index(&goal, &args.task_id)?;
        let current = goal.tasks[index].status;
        let mut next = args.status.unwrap_or(current);
        if next != current && !current.can_transition_to(next) {
            return Err(task_transition_error(&goal.tasks[index], next));
        }

        let executor_supplied = args
            .executor_task_id
            .as_deref()
            .is_some_and(|value| !single_line(value).is_empty());
        let child_supplied = args
            .child_thread_id
            .as_deref()
            .is_some_and(|value| !single_line(value).is_empty());
        let verifier_supplied = args
            .verifier_task_id
            .as_deref()
            .is_some_and(|value| !single_line(value).is_empty());
        if next == TaskStatus::Running
            && current != TaskStatus::Running
            && (!executor_supplied || !child_supplied)
        {
            return Err(KanbanError::invalid_transition(format!(
                "task {} cannot enter running without executor_task_id and child_thread_id",
                args.task_id
            )));
        }
        if next == TaskStatus::Verifying && current != TaskStatus::Verifying && !verifier_supplied {
            return Err(KanbanError::invalid_transition(format!(
                "task {} cannot enter verifying without verifier_task_id",
                args.task_id
            )));
        }

        let mut dependency_reset = false;
        if let Some(dependencies) = args.depends_on {
            if !current.dependencies_mutable() {
                return Err(KanbanError::invalid_transition(format!(
                    "task {} dependencies are frozen in {}",
                    args.task_id,
                    current.as_str()
                )));
            }
            let resolved = resolve_dependencies(&goal, &args.task_id, dependencies)?;
            goal.tasks[index].depends_on = resolved;
            self.check_no_cycle(&goal)?;
            if current == TaskStatus::Ready {
                let unmet = goal.tasks[index].blocked_by(&goal);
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
            let task = &mut goal.tasks[index];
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
            if let Some(executor_task_id) = args.executor_task_id {
                task.executor_task_id = clean_opt(executor_task_id);
            }
            if let Some(child_thread_id) = args.child_thread_id {
                task.child_thread_id = clean_opt(child_thread_id);
            }
            if let Some(verifier_task_id) = args.verifier_task_id {
                task.verifier_task_id = clean_opt(verifier_task_id);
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
            if next == TaskStatus::Running && current != TaskStatus::Running && !verifier_supplied {
                task.verifier_task_id = None;
            }
        }

        {
            let task = &goal.tasks[index];
            if next != current {
                match next {
                    TaskStatus::Ready => {
                        if goal.status != GoalStatus::Active {
                            return Err(KanbanError::invalid_transition(format!(
                                "goal {} is {}; task {} cannot enter ready",
                                goal.id,
                                goal.status.as_str(),
                                task.id
                            )));
                        }
                        if !task.has_acceptance() {
                            return Err(KanbanError::missing_acceptance(format!(
                                "task {} needs at least one acceptance item before ready",
                                task.id
                            )));
                        }
                        let unmet = task.blocked_by(&goal);
                        if !unmet.is_empty() {
                            return Err(KanbanError::dependency_unmet(format!(
                                "task {} dependencies are not done: {}",
                                task.id,
                                unmet.join(", ")
                            )));
                        }
                    }
                    TaskStatus::Running => {
                        if goal.status != GoalStatus::Active {
                            return Err(KanbanError::invalid_transition(format!(
                                "goal {} is {}; task {} cannot enter running",
                                goal.id,
                                goal.status.as_str(),
                                task.id
                            )));
                        }
                        if !task.has_acceptance() {
                            return Err(KanbanError::missing_acceptance(format!(
                                "task {} needs at least one acceptance item before running",
                                task.id
                            )));
                        }
                        let unmet = task.blocked_by(&goal);
                        if !unmet.is_empty() {
                            return Err(KanbanError::dependency_unmet(format!(
                                "task {} dependencies are not done: {}",
                                task.id,
                                unmet.join(", ")
                            )));
                        }
                    }
                    TaskStatus::Verifying => {
                        if task.verifier_task_id.is_none() {
                            return Err(KanbanError::invalid_transition(format!(
                                "task {} cannot enter verifying without verifier_task_id",
                                task.id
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
                    TaskStatus::Pending => {}
                }
            }
            if next == TaskStatus::Running
                && (task.executor_task_id.is_none() || task.child_thread_id.is_none())
            {
                return Err(KanbanError::invalid_transition(format!(
                    "task {} is running without executor_task_id and child_thread_id",
                    task.id
                )));
            }
            if next == TaskStatus::Verifying && task.verifier_task_id.is_none() {
                return Err(KanbanError::invalid_transition(format!(
                    "task {} is verifying without verifier_task_id",
                    task.id
                )));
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
            let task = &mut goal.tasks[index];
            if !next.retains_reason() {
                task.reason = None;
            }
            if next == TaskStatus::Running && current != TaskStatus::Running {
                task.attempts = task.attempts.saturating_add(1);
            }
            // 失败意味着上一轮验收结论失效：已通过/跳过的 item 重开，下一次
            // verifying → done 必须重新 pass。
            if next == TaskStatus::Failed && current != TaskStatus::Failed {
                for item in &mut task.items {
                    if matches!(item.status, ItemStatus::Done | ItemStatus::Skipped) {
                        item.status = ItemStatus::Pending;
                    }
                }
            }
            task.status = next;
        }
        goal.updated = peri_time::now_utc_rfc3339();
        self.save_goal(&goal)?;

        let task = &goal.tasks[index];
        Ok(to_json(json!({
            "task": TaskView::new(&goal, task),
            "ready_candidates": ready_candidates(&goal),
            "auto_pending": dependency_reset,
            "path": self.path(&goal)?,
        })))
    }

    pub(super) fn update_item(&self, args: UpdateItemArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let mut goal = self.store.load_goal(&args.goal_id)?;
        let task_index = find_task_index(&goal, &args.task_id)?;
        if goal.tasks[task_index].status.is_terminal() {
            return Err(KanbanError::invalid_transition(format!(
                "task {} is {}; acceptance items are frozen",
                args.task_id,
                goal.tasks[task_index].status.as_str()
            )));
        }
        validate_item_id(&args.item_id).map_err(KanbanError::invalid_argument)?;
        let item_index = goal.tasks[task_index]
            .item_index(&args.item_id)
            .ok_or_else(|| {
                KanbanError::not_found(format!(
                    "item {} does not exist in task {}",
                    args.item_id, args.task_id
                ))
            })?;
        let current = goal.tasks[task_index].items[item_index].status;
        let new_text = match args.text {
            Some(text) => {
                let text = single_line(&text);
                if text.is_empty() {
                    return Err(KanbanError::invalid_argument(
                        "acceptance item text must not be empty",
                    ));
                }
                Some(text)
            }
            None => None,
        };
        let text_changed = new_text
            .as_deref()
            .is_some_and(|text| text != goal.tasks[task_index].items[item_index].text);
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
            goal.tasks[task_index].items[item_index].text = text;
        }
        goal.tasks[task_index].items[item_index].status = next;
        goal.updated = peri_time::now_utc_rfc3339();
        self.save_goal(&goal)?;
        let task = &goal.tasks[task_index];
        let item = &task.items[item_index];
        Ok(to_json(json!({
            "item": ItemView::new(item),
            "task": TaskView::new(&goal, task),
        })))
    }

    pub(super) fn get_goal(&self, args: GetGoalArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let goal = self.store.load_goal(&args.goal_id)?;
        let view = args.view.unwrap_or(GoalViewKind::Summary);
        if args.task_id.is_some() && view != GoalViewKind::Task {
            return Err(KanbanError::invalid_argument(
                "task_id is only accepted with view=task",
            ));
        }

        let mut response = json!({
            "goal": GoalView::new(&goal),
            "ready_candidates": ready_candidates(&goal),
            "stale_dispatches": stale_dispatches(&goal),
            "unverified_dispatches": unverified_dispatches(&goal),
        });
        match view {
            GoalViewKind::Summary => {
                let tasks: Vec<TaskView> = goal
                    .tasks
                    .iter()
                    .map(|task| TaskView::new(&goal, task))
                    .collect();
                response["tasks"] = json!(tasks);
            }
            GoalViewKind::Full => {
                let tasks: Vec<TaskDetail> = goal
                    .tasks
                    .iter()
                    .map(|task| TaskDetail::new(&goal, task))
                    .collect();
                response["tasks"] = json!(tasks);
            }
            GoalViewKind::Task => {
                let task_id = args
                    .task_id
                    .as_deref()
                    .ok_or_else(|| KanbanError::invalid_argument("view=task requires task_id"))?;
                let index = find_task_index(&goal, task_id)?;
                response["task"] = json!(TaskDetail::new(&goal, &goal.tasks[index]));
            }
        }
        Ok(to_json(response))
    }

    pub(super) fn list_goals(&self, args: ListGoalsArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let mut goals = self.store.load_all_goals()?;
        if let Some(status) = args.status {
            goals.retain(|goal| goal.status == status);
        }
        sort_goals(&mut goals);
        let total = goals.len();
        let views: Vec<GoalView> = goals.iter().map(GoalView::new).collect();
        Ok(to_json(json!({
            "goals": views,
            "total": total,
        })))
    }

    pub(super) fn query(&self, args: QueryArgs) -> Result<String, KanbanError> {
        let _operation = self.operation_lock.lock();
        let mut goals = match args.goal_id {
            Some(goal_id) => vec![self.store.load_goal(&goal_id)?],
            None => self.store.load_all_goals()?,
        };
        sort_goals(&mut goals);

        let ready_only = args.ready_only.unwrap_or(false);
        let mut tasks = Vec::new();
        let mut candidates = Vec::new();
        for goal in &goals {
            for task in &goal.tasks {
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
                tasks.push(TaskView::new(goal, task));
            }
            candidates.extend(ready_candidates(goal));
        }
        let total = tasks.len();
        Ok(to_json(json!({
            "tasks": tasks,
            "ready_candidates": candidates,
            "total": total,
        })))
    }

    pub(super) fn check_no_cycle(&self, goal: &Goal) -> Result<(), KanbanError> {
        if let Some(cycle) = find_dependency_cycle(goal) {
            return Err(KanbanError::dependency_cycle(format!(
                "dependency cycle: {}",
                cycle.join(" -> ")
            )));
        }
        Ok(())
    }

    pub(super) fn path(&self, goal: &Goal) -> Result<String, KanbanError> {
        Ok(self.store.goal_path(&goal.id)?.display().to_string())
    }
}
