//! Stop/ToolEnded 双信号回收与 turn 结束兜底；异常诊断不抹去关闭义务。

use crate::langfuse::tracer::registry::types::ClosedSubagent;
use crate::langfuse::tracer::registry::types::IncompleteReason;
use crate::langfuse::tracer::registry::types::SubagentStatus;
use crate::langfuse::tracer::registry::types::SubagentStopInfo;
use crate::langfuse::tracer::registry::ActiveSubagent;
use crate::langfuse::tracer::registry::SubagentRegistry;
use crate::langfuse::tracer::tool_batch::{ToolBatch, ToolsBatchFlush};
use std::collections::{HashMap, HashSet};

impl SubagentRegistry {
    /// 父 ToolEnded:结束 invocation(不关闭 AGENT obs)。两信号齐备(Stop 已到)
    /// 时回收:flush child tool_batch → Closed → 返回关闭信息。
    pub(crate) fn on_invocation_tool_end(
        &mut self,
        agent_id: &str,
        tool_call_id: &str,
        output: &str,
        _is_error: bool,
    ) -> Option<ClosedSubagent> {
        let key = (agent_id.to_string(), tool_call_id.to_string());
        let inv = self.invocations.get_mut(&key)?;
        inv.tool_ended = true;
        inv.deferred_output = Some(output.to_string());
        if !inv.stop_received {
            return None; // 等 Stop 到达后再回收
        }
        let child = inv.bound_child.clone();
        let deferred = inv.deferred_output.clone();
        self.invocations.remove(&key);
        self.unbounded_invocations.retain(|k| k != &key);
        let child = child?;
        let sa = self.by_agent_id.get_mut(&child)?;
        if !matches!(
            sa.status,
            SubagentStatus::StopReceived | SubagentStatus::Active
        ) {
            return None;
        }
        let flush = std::mem::replace(&mut sa.tool_batch, ToolBatch::new()).flush();
        let closed = finish_observation(sa, &child, deferred, flush, None);
        Some(closed)
    }

    /// 内容事件归属 AGENT obs 时刷新最后子内容时刻(处理时刻)。
    /// 仅更新,不强制;close 时 end_time = max(stop_time, last_content_time)。
    pub(crate) fn touch_content_time(&mut self, agent_id: &str, ts: &str) {
        let Some(sa) = self.by_agent_id.get_mut(agent_id) else {
            return;
        };
        sa.last_content_time = later_rfc3339(&sa.last_content_time, ts);
    }

    /// SubagentStop:按状态迁移(暂存/StopReceived/回收),返回关闭信息(如有)
    pub(crate) fn on_subagent_stop(
        &mut self,
        _parent_agent_id: &str,
        child_agent_id: &str,
        result: &str,
        is_error: bool,
    ) -> Option<ClosedSubagent> {
        let stop = SubagentStopInfo {
            result: result.to_string(),
            is_error,
            stop_time: peri_time::now_utc_rfc3339(),
        };
        let Some(sa) = self.by_agent_id.get_mut(child_agent_id) else {
            tracing::warn!(
                target: "langfuse::subagent",
                %child_agent_id,
                "SubagentStop 无对应 Start(丢失/乱序),标记 MissingStart"
            );
            self.incomplete_count += 1;
            return None;
        };
        match sa.status {
            SubagentStatus::PendingInvocation => {
                // Start 已入 pending、Stop 先到:暂存,等 join 后补 obs 生命周期
                sa.stop = Some(stop);
                None
            }
            SubagentStatus::Active => {
                let key = sa.invocation_key.clone();
                sa.stop = Some(stop);
                // 同步更新 invocation 的 stop_received(join 时的快照可能早于 Stop)
                if let Some(key) = &key {
                    if let Some(inv) = self.invocations.get_mut(key) {
                        inv.stop_received = true;
                    }
                }
                if let Some(key) = key {
                    if self
                        .invocations
                        .get(&key)
                        .map(|i| i.tool_ended)
                        .unwrap_or(false)
                    {
                        return self.close_subagent(child_agent_id);
                    }
                }
                sa.status = SubagentStatus::StopReceived;
                None
            }
            SubagentStatus::StopReceived => {
                tracing::warn!(
                    target: "langfuse::subagent",
                    %child_agent_id,
                    "SubagentStop 重复(已 StopReceived),标记 DuplicateStop"
                );
                self.mark_incomplete(child_agent_id, IncompleteReason::DuplicateStop);
                None
            }
            SubagentStatus::Closed | SubagentStatus::Incomplete(_) => {
                tracing::warn!(
                    target: "langfuse::subagent",
                    %child_agent_id,
                    "SubagentStop 到达但已关闭/终态,标记 DuplicateStop"
                );
                self.mark_incomplete(child_agent_id, IncompleteReason::DuplicateStop);
                None
            }
        }
    }

    /// 关闭 AGENT obs + 回收 invocation(两信号齐备或兜底时调用)
    pub(super) fn close_subagent(&mut self, child_agent_id: &str) -> Option<ClosedSubagent> {
        let sa = self.by_agent_id.get_mut(child_agent_id)?;
        if !matches!(
            sa.status,
            SubagentStatus::Active | SubagentStatus::StopReceived
        ) {
            return None;
        }
        let flush = std::mem::replace(&mut sa.tool_batch, ToolBatch::new()).flush();
        let (key, deferred) = match &sa.invocation_key {
            Some(k) => {
                let deferred = self
                    .invocations
                    .get(k)
                    .and_then(|i| i.deferred_output.clone());
                (Some(k.clone()), deferred)
            }
            None => (None, None),
        };
        let closed = finish_observation(sa, child_agent_id, deferred, flush, None);
        if let Some(key) = key {
            self.invocations.remove(&key);
            self.unbounded_invocations.retain(|k| k != &key);
        }
        Some(closed)
    }

    /// 父 turn 只收尾自己的前台任务。后台任务的整个子树仍可能收到事件，
    /// 包括已收到 Stop、还在等父 ToolEnded 的子任务。先建边再遍历，避免依赖 Start 到达顺序。
    pub(crate) fn running_background_agents(&self) -> HashSet<String> {
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut stack = Vec::new();
        for (agent, sa) in &self.by_agent_id {
            if !matches!(
                sa.status,
                SubagentStatus::Active | SubagentStatus::StopReceived
            ) {
                continue;
            }
            if sa.is_background && sa.status == SubagentStatus::Active {
                stack.push(agent.as_str());
            }
            if let Some((parent, _)) = &sa.invocation_key {
                children.entry(parent).or_default().push(agent);
            }
        }
        for pending in &self.pending_starts {
            children
                .entry(&pending.parent_agent_id)
                .or_default()
                .push(&pending.child_agent_id);
        }
        let mut running = HashSet::new();
        while let Some(agent) = stack.pop() {
            if running.insert(agent.to_owned()) {
                if let Some(descendants) = children.remove(agent) {
                    stack.extend(descendants);
                }
            }
        }
        running
    }

    /// 最后一个事件桥已释放，未配对的调用不再可能收到 Start。
    pub(crate) fn cleanup_turn_end(&mut self) -> Vec<ClosedSubagent> {
        let closed = self.cleanup_parent_end(&HashSet::new());
        self.invocations.clear();
        self.unbounded_invocations.clear();
        closed
    }

    pub(crate) fn cleanup_parent_end(&mut self, running: &HashSet<String>) -> Vec<ClosedSubagent> {
        for pending in std::mem::take(&mut self.pending_starts) {
            if running.contains(&pending.child_agent_id) {
                self.pending_starts.push_back(pending);
            } else {
                self.mark_incomplete(&pending.child_agent_id, IncompleteReason::ParentLost);
            }
        }
        let mut unknown = HashSet::new();
        self.gate_cache.retain(|(agent, _)| {
            if running.contains(agent) {
                return true;
            }
            unknown.insert(agent.clone());
            false
        });
        for agent in unknown {
            self.mark_incomplete(&agent, IncompleteReason::UnknownAgent);
        }

        let mut closed = Vec::new();
        for (agent, sa) in &mut self.by_agent_id {
            if sa.observation_id.is_empty() || sa.observation_closed || running.contains(agent) {
                continue;
            }
            let flush = std::mem::replace(&mut sa.tool_batch, ToolBatch::new()).flush();
            let deferred = sa
                .invocation_key
                .as_ref()
                .and_then(|key| self.invocations.remove(key))
                .and_then(|inv| inv.deferred_output);
            let reason = match &sa.status {
                SubagentStatus::Incomplete(reason) => reason.clone(),
                SubagentStatus::StopReceived => IncompleteReason::ParentLost,
                _ => IncompleteReason::MissingStop,
            };
            closed.push(finish_observation(sa, agent, deferred, flush, Some(reason)));
        }
        // 父工具返回只证明交接完成，子 forwarder 可能尚未消费 Start。
        self.invocations
            .retain(|(parent, _), inv| match &inv.bound_child {
                Some(child) => running.contains(child),
                None => inv.tool_ended || running.contains(parent),
            });
        self.unbounded_invocations
            .retain(|key| self.invocations.contains_key(key));
        closed
    }
}

/// 所有正常/异常收尾共用的投影入口；调用方决定批次 flush 和 invocation 回收次序。
fn finish_observation(
    sa: &mut ActiveSubagent,
    child_agent_id: &str,
    deferred: Option<String>,
    flush: ToolsBatchFlush,
    incomplete_reason: Option<IncompleteReason>,
) -> ClosedSubagent {
    let stop = sa.stop.take().unwrap_or_else(|| SubagentStopInfo {
        result: String::new(),
        is_error: true,
        stop_time: peri_time::now_utc_rfc3339(),
    });
    let output = if stop.result.is_empty() {
        deferred.unwrap_or_default()
    } else {
        stop.result.clone()
    };
    let closed = ClosedSubagent {
        agent_id: child_agent_id.to_string(),
        observation_id: sa.observation_id.clone(),
        parent_observation_id: sa.parent_observation_id.clone(),
        start_time: sa.start_time.clone(),
        agent_name: sa.agent_name.clone(),
        input: sa.input.take(),
        output,
        stop_time: later_rfc3339(&stop.stop_time, &sa.last_content_time),
        is_error: stop.is_error,
        flush,
        incomplete_reason,
    };
    sa.observation_closed = true;
    if !matches!(sa.status, SubagentStatus::Incomplete(_)) {
        sa.status = SubagentStatus::Closed;
    }
    closed
}

/// 两个 rfc3339 字符串取较晚者(解析失败回退前者)。
/// 时间均由 `peri_time::now_utc_rfc3339()` 生成，解析后比较避免字符串字典序
/// 在"整秒无小数 vs 带小数"时误判。
fn later_rfc3339(a: &str, b: &str) -> String {
    match (
        chrono::DateTime::parse_from_rfc3339(a),
        chrono::DateTime::parse_from_rfc3339(b),
    ) {
        (Ok(x), Ok(y)) => {
            if y > x {
                b.to_string()
            } else {
                a.to_string()
            }
        }
        (Ok(_), Err(_)) => a.to_string(),
        (Err(_), Ok(_)) => b.to_string(),
        (Err(_), Err(_)) => a.to_string(),
    }
}
