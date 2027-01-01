//! 子 agent 优先绑定明确指定的父工具调用，缺少调用 ID 时按同父 FIFO 兼容。

use crate::langfuse::tracer::registry::types::AgentObsStart;
use crate::langfuse::tracer::registry::types::IncompleteReason;
use crate::langfuse::tracer::registry::types::StartPending;
use crate::langfuse::tracer::registry::types::SubagentInvocation;
use crate::langfuse::tracer::registry::types::SubagentStartOutcome;
use crate::langfuse::tracer::registry::types::SubagentStatus;
use crate::langfuse::tracer::registry::ActiveSubagent;
use crate::langfuse::tracer::registry::SubagentRegistry;
use crate::langfuse::tracer::tool_batch::ToolBatch;

impl SubagentRegistry {
    // ── invocation 注册与 join ───────────────────────────────────────────────

    /// Agent/Task 工具 ToolStart:登记 invocation(不创建任何 AGENT obs),
    /// 已经等待的同父 Start 中，优先唤醒明确指定本次调用的子 agent。
    pub(crate) fn register_invocation(
        &mut self,
        agent_id: &str,
        tool_call_id: &str,
        input: &serde_json::Value,
        parent_stage_span_id: &str,
    ) -> Option<SubagentStartOutcome> {
        let key = (agent_id.to_owned(), tool_call_id.to_owned());
        if self.invocations.contains_key(&key) || self.joined_invocations.contains(&key) {
            return None;
        }
        self.invocations.insert(
            key.clone(),
            SubagentInvocation {
                parent_agent_id: agent_id.to_owned(),
                tool_call_id: tool_call_id.to_owned(),
                parent_stage_span_id: parent_stage_span_id.to_owned(),
                input: input.clone(),
                bound_child: None,
                deferred_output: None,
                tool_ended: false,
                stop_received: false,
            },
        );
        self.unbounded_invocations.push_back(key);
        let child = self
            .pending_starts
            .iter()
            .filter(|start| {
                start.parent_agent_id == agent_id
                    && start
                        .parent_tool_call_id
                        .as_deref()
                        .is_none_or(|id| id == tool_call_id)
            })
            .min_by_key(|start| start.parent_tool_call_id.is_none())?
            .child_agent_id
            .clone();
        self.try_join(&child)
    }

    #[cfg(test)]
    pub(crate) fn on_subagent_start(
        &mut self,
        parent_agent_id: &str,
        child_agent_id: &str,
        agent_name: &str,
        is_background: bool,
    ) -> SubagentStartOutcome {
        self.on_subagent_start_with_call_id(
            parent_agent_id,
            child_agent_id,
            agent_name,
            is_background,
            None,
        )
    }

    /// 保留调用身份直至父工具到达，等待期间允许接收子任务终态。
    pub(crate) fn on_subagent_start_with_call_id(
        &mut self,
        parent_agent_id: &str,
        child_agent_id: &str,
        agent_name: &str,
        is_background: bool,
        parent_tool_call_id: Option<&str>,
    ) -> SubagentStartOutcome {
        // resume_thread_id 会复用 child_agent_id。已消费的调用即使隔了多次恢复
        // 也不能再次使用，迟到的 Start 更不能破坏正在执行的新一轮。
        if parent_tool_call_id.is_some_and(|call| {
            self.joined_invocations
                .contains(&(parent_agent_id.to_owned(), call.to_owned()))
        }) {
            return SubagentStartOutcome::Duplicate;
        }
        if let Some(previous) = self.by_agent_id.get(child_agent_id) {
            if !previous.observation_closed {
                tracing::warn!(
                    target: "langfuse::subagent",
                    %child_agent_id,
                    "SubagentStart 重复(前一次观测未关闭)"
                );
                // 显式调用冲突不能覆盖正在运行的线程；无 ID 时沿用原有异常诊断。
                if parent_tool_call_id.is_none() {
                    self.pending_starts
                        .retain(|start| start.child_agent_id != child_agent_id);
                    self.mark_incomplete(child_agent_id, IncompleteReason::DuplicateStart);
                }
                return SubagentStartOutcome::Duplicate;
            }
            // 仅显式的新调用可以复用已关闭的线程；旧事件缺少可区分的身份。
            if parent_tool_call_id.is_none_or(|call| call.trim().is_empty()) {
                return SubagentStartOutcome::Duplicate;
            }
        }
        // 占位登记:防 Stop/重复 Start 竞态;join 成功后补 obs 字段
        let now = peri_time::now_utc_rfc3339();
        self.by_agent_id.insert(
            child_agent_id.to_string(),
            ActiveSubagent {
                observation_id: String::new(),
                observation_closed: false,
                parent_observation_id: String::new(),
                start_time: now.clone(),
                last_content_time: now,
                agent_name: agent_name.to_string(),
                is_background,
                tool_batch: ToolBatch::new(),
                status: SubagentStatus::PendingInvocation,
                stop: None,
                invocation_key: None,
                input: None,
            },
        );
        self.pending_starts.push_back(StartPending {
            child_agent_id: child_agent_id.to_string(),
            parent_agent_id: parent_agent_id.to_string(),
            parent_tool_call_id: parent_tool_call_id.map(str::to_owned),
            agent_name: agent_name.to_string(),
            is_background,
        });
        tracing::info!(
            target: "langfuse::subagent",
            event = "subagent_start",
            %parent_agent_id,
            %child_agent_id,
            %agent_name,
            is_background,
            "SubagentStart 登记(pending join)"
        );
        if let Some(outcome) = self.try_join(child_agent_id) {
            return outcome;
        }
        SubagentStartOutcome::Pending
    }

    /// 尝试 join 指定 child 的 pending Start。成功 → 冻结父 span、缓存开始快照、
    /// 取出 gate 事件;若 Stop 与父 ToolEnded 均已到 → 立即关闭。
    pub(super) fn try_join(&mut self, child_agent_id: &str) -> Option<SubagentStartOutcome> {
        // 已被标记 incomplete(如缓存溢出)的 child 不再 join
        if matches!(
            self.by_agent_id.get(child_agent_id).map(|sa| &sa.status),
            Some(SubagentStatus::Incomplete(_))
        ) {
            self.pending_starts
                .retain(|sp| sp.child_agent_id != child_agent_id);
            return Some(SubagentStartOutcome::Duplicate);
        }
        let sp_pos = self
            .pending_starts
            .iter()
            .position(|sp| sp.child_agent_id == child_agent_id)?;
        let pending = &self.pending_starts[sp_pos];
        let key = match &pending.parent_tool_call_id {
            Some(call) => (pending.parent_agent_id.clone(), call.clone()),
            None => self
                .unbounded_invocations
                .iter()
                .find(|(parent, _)| parent == &pending.parent_agent_id)?
                .clone(),
        };
        let inv = self.invocations.get_mut(&key)?;
        if inv.bound_child.is_some() {
            return None;
        }

        // 仅成功匹配才移出等待队列；双信号收齐前仍保留主表调用记录。
        let sp = self.pending_starts.remove(sp_pos)?;
        self.unbounded_invocations.retain(|item| item != &key);
        let sa = self.by_agent_id.get_mut(child_agent_id).expect(
            "a pending start must retain its child registry entry until registration completes",
        );
        inv.bound_child = Some(sp.child_agent_id.clone());
        inv.stop_received = sa.stop.is_some();
        let obs = AgentObsStart {
            observation_id: format!("obs_{}", uuid::Uuid::now_v7()),
        };
        sa.observation_id = obs.observation_id.clone();
        sa.parent_observation_id = inv.parent_stage_span_id.clone();
        self.joined_invocations.insert(key.clone());
        sa.invocation_key = Some(key);
        sa.input = Some(inv.input.take());
        let had_stop = inv.stop_received;
        let tool_ended = inv.tool_ended;
        sa.status = if had_stop {
            SubagentStatus::StopReceived
        } else {
            SubagentStatus::Active
        };

        // 取出该 child 的 gate 缓存事件(重放由 tracer 执行)
        let replayed = self.take_gated_events(&sp.child_agent_id);

        // Stop 已到且父 ToolEnded 已到 → 立即关闭
        let immediately_close = if had_stop && tool_ended {
            self.close_subagent(&sp.child_agent_id)
        } else {
            None
        };

        tracing::info!(
            target: "langfuse::subagent",
            event = "subagent_joined",
            child_agent_id = %sp.child_agent_id,
            parent_agent_id = %sp.parent_agent_id,
            obs_id = %obs.observation_id,
            replayed = replayed.len(),
            "SubagentStart join 成功"
        );
        Some(SubagentStartOutcome::Joined {
            obs,
            replayed,
            immediately_close,
        })
    }
}
