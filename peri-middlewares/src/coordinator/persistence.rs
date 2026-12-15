//! 一次执行最多复核一次。观察已提交的本会话建卡 → 就绪回执，不读取历史、
//! 扫描共享看板或保存工具正文。回执仅提示可能漏做，绝不构成授权或派发指令。
use super::{
    hook_state, AgentOutput, AgentResult, CoordinatorMiddleware, Middleware, ToolCall, ToolResult,
};
use crate::completion_reminder::CompletionReminder;
use peri_acp_types::builtin_mcp::is_v5_server_name;
use peri_acp_types::interaction::InteractionAttribution;
use peri_acp_types::system_reminder::{
    ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
    ReminderSource, SystemReminder, SYSTEM_REMINDER_VERSION,
};
use peri_acp_types::tools::ToolExecutionStatus;
use peri_agent::goal::GoalStatus;
use peri_agent::session::{MessagePolicy, MessageSource};
use serde::Deserialize;

// 回执也含共享看板 ready_candidates 和自由文本。仅借用本卡必要字段，
// 其余字段由反序列化器跳过，不复制到上下文或提醒中。
#[derive(Deserialize)]
struct Receipt<'a> {
    #[serde(borrow)]
    task: Card<'a>,
}

#[derive(Deserialize)]
struct Card<'a> {
    id: &'a str,
    status: &'a str,
    owner_session: &'a str,
    attempts: u32,
    // ready 卡也可能已写入绑定，此时两个 dispatch 标记仍为 false。
    executor_task_id: Option<serde::de::IgnoredAny>,
    child_thread_id: Option<serde::de::IgnoredAny>,
    verifier_task_id: Option<serde::de::IgnoredAny>,
    stale_dispatch: bool,
    unverified_dispatch: bool,
    blocked_by: Vec<serde::de::IgnoredAny>,
    item_counts: Counts,
}

#[derive(Deserialize)]
struct Counts {
    total: usize,
}

pub(super) struct ReviewWindow {
    owner: InteractionAttribution,
    bound_call: Option<String>,
    prior_goal: IdleGoal,
    phase: Phase,
}

#[derive(PartialEq, Eq, Debug)]
enum IdleGoal {
    Absent,
    Completed(String),
}

fn idle_goal(snapshot: peri_agent::goal::GoalViewSnapshot) -> Option<IdleGoal> {
    match snapshot.status {
        None => Some(IdleGoal::Absent),
        Some(GoalStatus::Complete) => snapshot.goal_id.map(IdleGoal::Completed),
        _ => None,
    }
}

enum Phase {
    Initial,
    Open,
    Created(String),
    Ready(String),
}

// 只允许来自内置看板、已提交且未截断的单次操作。拒绝和并行批次没有
// 可靠的写入顺序。任何不匹配都丢弃窗口，不能用旧卡重新激活。
impl ReviewWindow {
    fn observe(&mut self, results: &[(ToolCall, ToolResult)]) -> Option<()> {
        let [(call, result)] = results else {
            return None;
        };
        if result.is_error || call.id != result.tool_call_id || call.name != result.tool_name {
            return None;
        }
        let bound_call = self.bound_call.take();
        if matches!(self.phase, Phase::Open)
            && matches!(
                call.name.as_str(),
                "ToolSearch" | "SkillTool" | "DiscoverSkillsTool" | "ReadContextArchive"
            )
        {
            return Some(());
        }
        if bound_call.as_deref() != Some(&call.id) || call.name != "Kanban" {
            return None;
        }
        let InteractionAttribution::ModelTurn { session_id, .. } = &self.owner else {
            return None;
        };
        let action = call.input["action"].as_str()?;
        if matches!(self.phase, Phase::Open) && matches!(action, "query" | "get_task") {
            return Some(());
        }
        // 只剥离由本条结构化证据生成的精确后缀，不从正文猜测执行状态。
        let facts = result.execution.as_ref()?;
        if facts.status != ToolExecutionStatus::Completed || facts.output_truncated {
            return None;
        }
        let body = result
            .output
            .strip_suffix(&format!("\n{}", facts.render_summary()))
            .unwrap_or(&result.output);
        let task = serde_json::from_str::<Receipt<'_>>(body).ok()?.task;
        let id = task.id;
        if id.is_empty()
            || id.len() > 128
            || task.owner_session != session_id.as_str()
            || task.attempts != 0
            || task.executor_task_id.is_some()
            || task.child_thread_id.is_some()
            || task.verifier_task_id.is_some()
            || task.stale_dispatch
            || task.unverified_dispatch
            || !task.blocked_by.is_empty()
        {
            return None;
        }
        match (&self.phase, action, task.status) {
            (Phase::Open, "create_task", "pending") => self.phase = Phase::Created(id.to_owned()),
            (Phase::Created(old), "add_item" | "get_task", "pending")
            | (Phase::Ready(old), "get_task", "ready")
                if old == id && call.input["task_id"] == id => {}
            (Phase::Created(old), "update_task", "ready")
                if old == id
                    && call.input["task_id"] == id
                    && call.input["status"] == "ready"
                    && task.item_counts.total > 0 =>
            {
                self.phase = Phase::Ready(id.to_owned())
            }
            _ => return None,
        }
        Some(())
    }
}

impl CoordinatorMiddleware {
    pub(super) fn begin_review(&self, state: &dyn hook_state::BeforeAgentState) {
        // 仅首批真实用户输入可开启。已完成的历史目标不妨碍新工作。
        *self.review.lock() = None;
        if !self.mode.is_active() || state.input_message_ids().is_none_or(|ids| ids.is_empty()) {
            return;
        }
        let Some(owner @ InteractionAttribution::ModelTurn { .. }) =
            state.interaction_attribution()
        else {
            return;
        };
        let Some(prior_goal) = self.idle_goal() else {
            return;
        };
        *self.review.lock() = Some(ReviewWindow {
            owner,
            bound_call: None,
            prior_goal,
            phase: Phase::Initial,
        });
    }

    fn idle_goal(&self) -> Option<IdleGoal> {
        idle_goal(self.goal.as_ref().map(|g| g.snapshot()).unwrap_or_default())
    }

    pub(super) fn observe_input(&self, state: &dyn hook_state::BeforeInputState) {
        // MiddlewareChain 首批逐槽调用 before_agent → before_input，后续输入仅触发后者。
        let mut window = self.review.lock();
        if let Some(run) = window.as_mut() {
            if matches!(run.phase, Phase::Initial)
                && state.interaction_attribution().as_ref() == Some(&run.owner)
            {
                run.phase = Phase::Open;
            } else {
                *window = None;
            }
        }
    }

    pub(super) fn bind_call(&self, state: &dyn hook_state::BeforeToolState, call: &ToolCall) {
        let mut window = self.review.lock();
        let Some(run) = window.as_mut() else {
            return;
        };
        run.bound_call = None;
        if call.name != "Kanban"
            || !self.mode.is_active()
            || state.interaction_attribution().as_ref() != Some(&run.owner)
        {
            return;
        }
        if state.tool_origin(&call.id).is_some_and(|origin| {
            origin.mcp_tool_name.as_deref() == Some("Kanban")
                && origin
                    .builtin_mcp_instance
                    .as_deref()
                    .is_some_and(|name| is_v5_server_name(name) || name == "kanban")
        }) {
            run.bound_call = Some(call.id.clone());
        }
    }

    pub(super) fn observe_commit(
        &self,
        state: &dyn hook_state::AfterToolsBatchState,
        results: &[(ToolCall, ToolResult)],
    ) {
        let mut window = self.review.lock();
        if let Some(run) = window.as_mut() {
            if !self.mode.is_active()
                || state.interaction_attribution().as_ref() != Some(&run.owner)
                || run.observe(results).is_none()
            {
                *window = None;
            }
        }
    }

    pub(super) async fn review_completion(
        &self,
        state: &mut dyn hook_state::AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        // 先消费，再判准入。已有消息、后台任务和 Goal 均有自己的唤醒路径。
        let Some(ReviewWindow {
            owner,
            prior_goal,
            phase: Phase::Ready(_),
            ..
        }) = self.review.lock().take()
        else {
            return Ok(output.clone());
        };
        if output.stop_reason.is_some()
            || output.block_continue.is_some()
            || state.interaction_attribution().as_ref() != Some(&owner)
        {
            return Ok(output.clone());
        }
        let queue = state.v2_producer();
        queue.await_pending_enqueues().await;
        if !matches!(queue.is_empty().await, Ok(true))
            || !self.mode.is_active()
            || self.idle_goal() != Some(prior_goal)
        {
            return Ok(output.clone());
        }
        let InteractionAttribution::ModelTurn { binding, .. } = owner else {
            return Ok(output.clone());
        };
        let Some(admission) = CompletionReminder::admit(state, output) else {
            return Ok(output.clone());
        };
        let reminder = SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Guidance,
            source: ReminderSource("coordinator".into()),
            kind: "review_ready".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Required,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "Review the latest user instructions and the card just marked ready. This grants no authority. \
                Respect pauses and cancellation. For plan-only requests, finish requested reviews and revisions without implementing. \
                Wait only on work needing approval. Before taking an unfinished approved step, recheck that card, scope and receipts. \
                Never repeat an uncertain launch. Yield if no safe action remains.".into(),
            summary: Some("复核本轮新建卡片的授权与剩余工作".into()),
            metadata: serde_json::json!({}),
        };
        admission.enqueue(
            self.name(),
            reminder,
            MessageSource::SystemInjected,
            MessagePolicy::continue_current_run(binding),
            "coordinator_review",
        )
    }
}

#[cfg(test)]
#[path = "persistence_unit_test.rs"]
mod persistence_unit_test;
