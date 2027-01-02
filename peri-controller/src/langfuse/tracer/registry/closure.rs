//! Stop/ToolEnded 双信号回收与 turn 结束兜底；异常诊断不抹去关闭义务。

use crate::langfuse::tracer::registry::types::ClosedSubagent;
use crate::langfuse::tracer::registry::types::IncompleteReason;
use crate::langfuse::tracer::registry::types::SubagentStatus;
use crate::langfuse::tracer::registry::types::SubagentStopInfo;
use crate::langfuse::tracer::registry::ActiveSubagent;
use crate::langfuse::tracer::registry::SubagentRegistry;
use crate::langfuse::tracer::tool_batch::{ToolBatch, ToolsBatchFlush};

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

    // ── on_turn_end 兜底 ─────────────────────────────────────────────────────

    /// 清理未收 Stop 的活跃条目、pending Start、gate 缓存与残留 invocation。
    /// 返回兜底关闭的 AGENT obs(metadata 携带 incomplete_reason)。
    ///
    /// 跨父 turn 的后台分支处于 Active/PendingInvocation 时整套状态保留到自身
    /// stop/join；已收 Stop 或已进入 Incomplete 的后台条目在此收尾，避免泄漏。
    pub(crate) fn cleanup_turn_end(&mut self) -> Vec<ClosedSubagent> {
        use std::collections::HashSet;

        let mut closed = Vec::new();
        // 1. pending Start 未 join → ParentLost；仍在运行的后台分支保留等 join。
        let drop_pending: HashSet<String> = self
            .pending_starts
            .iter()
            .filter(|sp| !self.runs_past_turn(&sp.child_agent_id))
            .map(|sp| sp.child_agent_id.clone())
            .collect();
        self.pending_starts
            .retain(|sp| !drop_pending.contains(&sp.child_agent_id));
        for child in drop_pending {
            self.mark_incomplete(&child, IncompleteReason::ParentLost);
        }
        // 2. gate 缓存残留(Start 从未到达/已终态)→ UnknownAgent；
        //    后台运行分支缓存保留到 join 重放。
        let gate_cache = std::mem::take(&mut self.gate_cache);
        let mut remaining_unknown = HashSet::new();
        for (agent, ev) in gate_cache {
            if self.runs_past_turn(&agent) {
                self.gate_cache.push_back((agent, ev));
            } else if self.outlives_turn(&agent) {
                drop(ev);
            } else {
                drop(ev);
                remaining_unknown.insert(agent);
            }
        }
        for agent in remaining_unknown {
            self.mark_incomplete(&agent, IncompleteReason::UnknownAgent);
        }
        // 3. 关闭所有已打开且不跨 turn 存活的观测；Incomplete 诊断不抹去关闭义务。
        let active: Vec<String> = self
            .by_agent_id
            .iter()
            .filter(|(_, sa)| !sa.observation_id.is_empty() && !sa.observation_closed)
            .map(|(k, _)| k.clone())
            .collect();
        for agent in active {
            if self.runs_past_turn(&agent) {
                continue;
            }
            let outliving = self.outlives_turn(&agent);
            let (reason, key, deferred, flush) = {
                let sa = self.by_agent_id.get_mut(&agent).expect(
                    "closing an observation must retain its registry entry until closure completes",
                );
                let reason = match &sa.status {
                    SubagentStatus::Incomplete(reason) => Some(reason.clone()),
                    _ if outliving => None,
                    _ => Some(IncompleteReason::MissingStop),
                };
                let flush = std::mem::replace(&mut sa.tool_batch, ToolBatch::new()).flush();
                let deferred = match &sa.invocation_key {
                    Some(k) => self
                        .invocations
                        .get(k)
                        .and_then(|i| i.deferred_output.clone()),
                    None => None,
                };
                (reason, sa.invocation_key.clone(), deferred, flush)
            };
            let sa = self.by_agent_id.get_mut(&agent).expect(
                "closing an observation must retain its registry entry until closure completes",
            );
            closed.push(finish_observation(sa, &agent, deferred, flush, reason));
            if let Some(key) = key {
                self.invocations.remove(&key);
                self.unbounded_invocations.retain(|k| k != &key);
            }
        }
        // 4. 前台/未绑定残留 invocation 清除(Start 丢失)；
        //    后台运行分支保留 invocation，并把父 turn 结束视为父工具信号终结，
        //    避免子 agent 之后 Stop 时因缺失 ToolEnded 永久停在 StopReceived。
        let keep: HashSet<(String, String)> = self
            .invocations
            .iter()
            .filter(|(_, inv)| {
                inv.bound_child
                    .as_deref()
                    .is_some_and(|child| self.runs_past_turn(child))
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in &keep {
            if let Some(inv) = self.invocations.get_mut(key) {
                inv.tool_ended = true;
            }
        }
        let removed: Vec<(String, String)> = self
            .invocations
            .keys()
            .filter(|key| !keep.contains(*key))
            .cloned()
            .collect();
        if !removed.is_empty() {
            tracing::warn!(
                target: "langfuse::subagent",
                left = removed.len(),
                "on_turn_end:残留未绑定 invocation 清除(Start 丢失)"
            );
            for key in removed {
                self.invocations.remove(&key);
            }
        }
        let invocations = &self.invocations;
        self.unbounded_invocations
            .retain(|key| invocations.contains_key(key));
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
        input: sa.input.clone(),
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
