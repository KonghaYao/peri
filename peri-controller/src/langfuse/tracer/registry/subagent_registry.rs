//! Subagent registry.

use std::collections::HashSet;

use super::{
    GateEvent, HashMap, IncompleteReason, Ownership, StartPending, SubagentInvocation,
    SubagentStatus, SubagentStopInfo, ToolBatch, VecDeque,
};

/// 注册闸门缓存上限(有界,防未知 agent 无限灌入)
pub(crate) const GATE_CACHE_LIMIT: usize = 64;

/// 表 1:内容归属条目(AGENT obs 生命周期 + 该 child 自己的 ToolBatch)
pub(crate) struct ActiveSubagent {
    /// AGENT obs id(join 时生成;PendingInvocation 阶段为空串)
    pub observation_id: String,
    /// 观测关闭与异常诊断分开记录；仅统一关闭入口置 true。
    pub(super) observation_closed: bool,
    /// 冻结:join 时从 invocation 取的父 stage span id(防漂移/防环)
    pub parent_observation_id: String,
    /// Start join 时刻(rfc3339)
    pub start_time: String,
    /// 该 AGENT obs 下最后一个子内容事件的处理时刻(rfc3339);
    /// 关闭时 end_time 取 max(stop_time, last_content_time),
    /// 防 Stop 事件乱序/同毫秒早到把 AGENT obs 时长虚标为 0
    pub last_content_time: String,
    pub agent_name: String,
    pub is_background: bool,
    /// 该 subagent 自己的 ToolBatch(内容工具归属)
    pub tool_batch: ToolBatch,
    pub status: SubagentStatus,
    /// Stop 载荷(result/is_error/stop_time);Stop 先到时暂存
    pub stop: Option<SubagentStopInfo>,
    /// 已绑定的 (parent_agent_id, tool_call_id)
    pub invocation_key: Option<(String, String)>,
    /// 父 Agent 工具 input(join 时从 invocation 克隆;AGENT obs 的 input)
    pub input: Option<serde_json::Value>,
}

pub(crate) struct SubagentRegistry {
    /// 表 1:内容归属(child_agent_id → ActiveSubagent)
    pub(super) by_agent_id: HashMap<String, ActiveSubagent>,
    /// 表 2:调用关联((parent_agent_id, tool_call_id) → SubagentInvocation)
    pub(super) invocations: HashMap<(String, String), SubagentInvocation>,
    /// 未绑定 invocation 的 FIFO 索引(join 用;回收时移除)
    pub(super) unbounded_invocations: VecDeque<(String, String)>,
    /// Start 先于父 ToolStart 到达(等 join)
    pub(super) pending_starts: VecDeque<StartPending>,
    /// child 内容事件缓存(等 Start;有界)
    pub(super) gate_cache: VecDeque<(String, GateEvent)>,
    /// 注入的主 agent 身份(per-turn;None = 未注入,fallback 兼容旧测试)
    pub(super) main_agent_id: Option<String>,
    /// 未注入 main_agent_id 时的 fallback 判定 warn 只打一次(Cell:is_main_agent 只借 &self)
    pub(super) warned_no_main_agent: std::cell::Cell<bool>,
    /// incomplete 累计计数(供诊断/测试)
    pub(super) incomplete_count: u64,
}

impl SubagentRegistry {
    pub(crate) fn new() -> Self {
        Self {
            by_agent_id: HashMap::new(),
            invocations: HashMap::new(),
            unbounded_invocations: VecDeque::new(),
            pending_starts: VecDeque::new(),
            gate_cache: VecDeque::new(),
            main_agent_id: None,
            warned_no_main_agent: std::cell::Cell::new(false),
            incomplete_count: 0,
        }
    }

    // ── 主 agent 身份 ────────────────────────────────────────────────────────

    pub(crate) fn set_main_agent_id(&mut self, id: String) {
        self.main_agent_id = Some(id);
    }

    /// 主 agent 判定:已注入 → 相等;未注入 → 非 registry 成员视为主 agent
    /// (兼容旧测试/未注入路径,必须 warn 一次)
    pub(crate) fn is_main_agent(&self, agent_id: &str) -> bool {
        if let Some(main) = &self.main_agent_id {
            return agent_id == main;
        }
        let is_main = !self.by_agent_id.contains_key(agent_id);
        if is_main && !self.warned_no_main_agent.get() {
            tracing::warn!(
                target: "langfuse::subagent",
                %agent_id,
                "main_agent_id 未注入:非 registry 成员视为主 agent(仅未注入路径)"
            );
            self.warned_no_main_agent.set(true);
        }
        is_main
    }

    // ── 内容归属决策 ──────────────────────────────────────────────────────────

    /// 内容事件归属:by_agent_id(Active/StopReceived)→ Subagent;
    /// PendingInvocation/Incomplete → Unknown(走闸门/跳过);主 agent → Main
    pub(crate) fn ownership(&self, agent_id: &str) -> Ownership {
        if let Some(sa) = self.by_agent_id.get(agent_id) {
            return match sa.status {
                SubagentStatus::PendingInvocation => Ownership::Unknown,
                SubagentStatus::Incomplete(_) => Ownership::Unknown,
                _ => Ownership::Subagent,
            };
        }
        if self.is_main_agent(agent_id) {
            return Ownership::Main;
        }
        Ownership::Unknown
    }

    pub(crate) fn observation_id_of(&self, agent_id: &str) -> Option<String> {
        self.by_agent_id
            .get(agent_id)
            .filter(|sa| !sa.observation_id.is_empty())
            .map(|sa| sa.observation_id.clone())
    }

    /// 该 agent 是否属于跨父 turn 存活的后台分支（自身或祖先为后台子 agent）。
    ///
    /// 只描述生命周期归属，不代表状态仍可继续接收事件；turn-end 清理判断是否
    /// 保留观测时还需结合 [`Self::runs_past_turn`]。
    pub(crate) fn outlives_turn(&self, agent_id: &str) -> bool {
        let mut current = agent_id.to_string();
        let mut visited = HashSet::new();
        loop {
            if self.main_agent_id.as_deref() == Some(current.as_str()) {
                return false;
            }
            if !visited.insert(current.clone()) {
                tracing::warn!(
                    target: "langfuse::subagent",
                    %agent_id,
                    "subagent parent 链成环,终止跨 turn 判定"
                );
                return false;
            }
            let Some(sa) = self.by_agent_id.get(&current) else {
                return false;
            };
            if sa.is_background {
                return true;
            }
            let Some(parent) = self.parent_agent_id(&current).map(str::to_string) else {
                return false;
            };
            if parent == current {
                return false;
            }
            current = parent;
        }
    }

    /// turn 结束时仍应保留其状态（AGENT obs、stage、generation、invocation）的
    /// 后台分支。已收到 Stop 或进入 Incomplete 的后台条目仍应在本次收尾关闭。
    pub(crate) fn runs_past_turn(&self, agent_id: &str) -> bool {
        self.outlives_turn(agent_id)
            && self.by_agent_id.get(agent_id).is_some_and(|sa| {
                sa.stop.is_none()
                    && matches!(
                        sa.status,
                        SubagentStatus::Active | SubagentStatus::PendingInvocation
                    )
            })
    }

    fn parent_agent_id(&self, agent_id: &str) -> Option<&str> {
        if let Some(sa) = self.by_agent_id.get(agent_id) {
            if let Some(key) = &sa.invocation_key {
                if let Some(inv) = self.invocations.get(key) {
                    return Some(inv.parent_agent_id.as_str());
                }
            }
        }
        self.pending_starts
            .iter()
            .rev()
            .find(|sp| sp.child_agent_id == agent_id)
            .map(|sp| sp.parent_agent_id.as_str())
    }

    /// 该 agent 自己的 ToolBatch(仅 Subagent 归属时调用)
    pub(crate) fn tool_batch_mut(&mut self, agent_id: &str) -> &mut ToolBatch {
        &mut self
            .by_agent_id
            .get_mut(agent_id)
            .expect("registered subagent")
            .tool_batch
    }

    pub(crate) fn has_invocation(&self, agent_id: &str, tool_call_id: &str) -> bool {
        self.invocations
            .contains_key(&(agent_id.to_string(), tool_call_id.to_string()))
    }

    // ── 诊断/测试 ────────────────────────────────────────────────────────────

    pub(crate) fn status_of(&self, agent_id: &str) -> Option<&SubagentStatus> {
        self.by_agent_id.get(agent_id).map(|sa| &sa.status)
    }

    #[cfg(test)]
    pub(crate) fn invocation_key_of(&self, agent_id: &str) -> Option<(String, String)> {
        self.by_agent_id
            .get(agent_id)
            .and_then(|sa| sa.invocation_key.clone())
    }

    pub(crate) fn incomplete_count(&self) -> u64 {
        self.incomplete_count
    }

    pub(crate) fn by_agent_id_len(&self) -> usize {
        self.by_agent_id.len()
    }

    pub(super) fn mark_incomplete(&mut self, child_agent_id: &str, reason: IncompleteReason) {
        if let Some(sa) = self.by_agent_id.get_mut(child_agent_id) {
            if let SubagentStatus::Incomplete(_) = sa.status {
                return; // 已是终态
            }
            sa.status = SubagentStatus::Incomplete(reason.clone());
        } else {
            // 未知 agent(Start 从未到达):插入占位记录(orphan 标记,不产生 obs,
            // 后续内容事件归属 Unknown 继续走闸门/丢弃)
            let now = peri_time::now_utc_rfc3339();
            self.by_agent_id.insert(
                child_agent_id.to_string(),
                ActiveSubagent {
                    observation_id: String::new(),
                    observation_closed: false,
                    parent_observation_id: String::new(),
                    start_time: now.clone(),
                    last_content_time: now,
                    agent_name: "unknown".to_string(),
                    is_background: false,
                    tool_batch: ToolBatch::new(),
                    status: SubagentStatus::Incomplete(reason.clone()),
                    stop: None,
                    invocation_key: None,
                    input: None,
                },
            );
        }
        self.incomplete_count += 1;
        tracing::warn!(
            target: "langfuse::subagent",
            %child_agent_id,
            reason = ?reason,
            "subagent 标记 incomplete"
        );
    }
}
