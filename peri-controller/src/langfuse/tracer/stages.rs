//! ReAct 5 阶段 Span 生命周期管理器。
//!
//! 管理从 Receive → Reason → Act → Compact → End 5 个阶段的 span 生命周期：
//! - on_stage_start：开始新阶段 span（自动结束同一 agent 的前一个阶段）
//! - on_stage_end：结束当前阶段（校验 handle 匹配，避免并行 subagent 交错误清）
//! - on_mq_drained：记录消息队列排空计数（Receive 阶段专用）
//! - on_workflow_start / on_workflow_end：管理 Act 阶段的 Workflow 子 span
//!
//! ## 并行 SubAgent 支持
//!
//! stage slot 按 `agent_id` 隔离（`HashMap<String, ActiveStage>`）：主 agent 与各
//! subagent 的 StageStarted/StageEnded 事件交错到达时互不覆盖，解决并行 subagent
//! 场景下 stage span 父子关系错乱（span 挂错、成对丢失）的问题。

use peri_agent::agent::events::{Stage, StageStatus};
use std::collections::{HashMap, HashSet};

/// 无 agent 标识的 v1 事件（ExecutorEvent 路径 / tracer 直调）使用的固定 slot key。
/// v2 ObserveEvent 路径使用事件自带的 agent_id 字符串。
pub(crate) const MAIN_AGENT_KEY: &str = "main";

#[derive(Clone, Debug)]
pub struct StageHandle {
    pub span_id: String,
    pub stage: Stage,
    pub start_time: String,
    pub trace_id: String,
    pub parent_observation_id: String,
}

#[derive(Clone)]
pub(crate) struct WorkflowStartRecord {
    pub workflow_id: String,
    pub span_id: String,
    pub stage_span_id: String,
    pub trace_id: String,
    pub start_time: String,
    pub plan: String,
    pub parent_observation_id: String,
}

pub(crate) struct WorkflowEndRecord {
    pub start: WorkflowStartRecord,
    pub agents_spawned: usize,
    pub tool_calls: usize,
}

#[derive(Clone)]
pub(crate) struct MqDrainedStats {
    pub prompt: usize,
    pub defer: usize,
    pub info: usize,
    /// 本批最早入队时间；None 表示没有可用值，排队等待必须保持 null。
    pub oldest_enqueued_at: Option<String>,
}

struct ActiveStage {
    handle: StageHandle,
    mq_stats: Option<MqDrainedStats>,
}

pub(crate) struct StageSpans {
    /// 各 agent 的活跃 stage（key = agent_id）。并行 subagent 各自独立 slot。
    active: HashMap<String, ActiveStage>,
    workflows: HashMap<String, WorkflowStartRecord>,
    closed_stage_spans: HashSet<String>,
}

impl StageSpans {
    pub(crate) fn new() -> Self {
        Self {
            active: HashMap::new(),
            workflows: HashMap::new(),
            closed_stage_spans: HashSet::new(),
        }
    }

    /// 开始新阶段 span，返回 (新 handle, 被覆盖的旧 handle)。
    ///
    /// 自动结束同一 agent 的前一个 stage（清理状态，事件构造在外层）——
    /// 只清理该 agent 自己的 slot，并行 subagent 的 stage 互不影响。
    /// 被覆盖的旧 handle 返回给调用方，由 tracer 立即补发其合并 SpanCreate：
    /// 旧 stage 的 StageEnded 可能因乱序/重放丢失，若不发则工具 batch 的
    /// parent 会引用一个从未创建的 span（孤儿 batch）。
    pub(crate) fn on_stage_start(
        &mut self,
        agent_id: &str,
        stage: Stage,
        trace_id: &str,
        _attempt_id: &str,
        parent_observation_id: &str,
    ) -> (StageHandle, Option<StageHandle>) {
        let replaced = self.active.remove(agent_id).map(|a| a.handle);
        let span_id = format!("span_{}", uuid::Uuid::now_v7());
        let start_time = peri_time::now_utc_rfc3339();
        let handle = StageHandle {
            span_id: span_id.clone(),
            stage,
            start_time: start_time.clone(),
            trace_id: trace_id.to_string(),
            parent_observation_id: parent_observation_id.to_string(),
        };
        let mq_stats = if stage == Stage::Receive {
            Some(MqDrainedStats {
                prompt: 0,
                defer: 0,
                info: 0,
                oldest_enqueued_at: None,
            })
        } else {
            None
        };
        self.active
            .insert(agent_id.to_string(), ActiveStage { handle, mq_stats });
        (
            StageHandle {
                span_id,
                stage,
                start_time,
                trace_id: trace_id.to_string(),
                parent_observation_id: parent_observation_id.to_string(),
            },
            replaced,
        )
    }

    pub(crate) fn on_stage_end(
        &mut self,
        agent_id: &str,
        handle: &StageHandle,
        _status: StageStatus,
    ) -> bool {
        // 仅当 handle 匹配该 agent 当前活跃 stage 时才清理。
        // 不匹配说明该 span 已被同一 agent 的新 stage 覆盖（或事件乱序），
        // 不误清其他 agent 的活跃 slot。
        let mismatched = match self.active.get(agent_id) {
            Some(a) => a.handle.span_id != handle.span_id,
            None => true,
        };
        if mismatched {
            tracing::warn!(
                target: "langfuse::stages",
                agent_id,
                span_id = %handle.span_id,
                "StageEnded handle 与活跃 stage 不匹配，跳过清理"
            );
            return false;
        }
        self.active.remove(agent_id);
        true
    }

    /// 取出不满足保留条件的活跃 stage handle（turn 结束 / subagent 关闭兜底用）。
    /// 对应 stage 的 StageEnded 可能因事件流截断/乱序丢失，由调用方立即补发
    /// 合并 SpanCreate，否则工具 batch 的 parent 引用一个从未创建的 span。
    pub(crate) fn take_active_except(&mut self, keep: impl Fn(&str) -> bool) -> Vec<StageHandle> {
        let remove: Vec<String> = self
            .active
            .keys()
            .filter(|agent_id| !keep(agent_id))
            .cloned()
            .collect();
        remove
            .into_iter()
            .filter_map(|agent_id| self.active.remove(&agent_id).map(|a| a.handle))
            .collect()
    }

    /// 取出指定 agent 的活跃 stage handle（subagent 关闭兜底用）。
    pub(crate) fn take_active(&mut self, agent_id: &str) -> Option<StageHandle> {
        self.active.remove(agent_id).map(|a| a.handle)
    }

    pub(crate) fn active_stage(&self, agent_id: &str) -> Option<Stage> {
        self.active.get(agent_id).map(|a| a.handle.stage)
    }

    pub(crate) fn active_handle(&self, agent_id: &str) -> Option<&StageHandle> {
        self.active.get(agent_id).map(|a| &a.handle)
    }

    pub(crate) fn on_mq_drained(&mut self, agent_id: &str, stats: MqDrainedStats) {
        if let Some(a) = self.active.get_mut(agent_id) {
            if a.handle.stage == Stage::Receive {
                a.mq_stats = Some(stats);
            }
        }
    }

    pub(crate) fn mq_stats(&self, agent_id: &str) -> Option<MqDrainedStats> {
        self.active.get(agent_id).and_then(|a| a.mq_stats.clone())
    }

    pub(crate) fn on_workflow_start(
        &mut self,
        workflow_id: &str,
        plan: &str,
    ) -> Option<&WorkflowStartRecord> {
        // Workflow 是 v1 主 agent 概念，无 agent_id 事件来源。固定使用
        // MAIN_AGENT_KEY slot：并行 subagent 的 Act stage 与主 agent 同时
        // 活跃时，workflow span 不再可能挂到任意 Act slot（此前可能存错或
        // 在 on_workflow_end 时因选到 subagent 的 slot 而无法关闭）。
        let active = self.active.get(MAIN_AGENT_KEY)?;
        if active.handle.stage != Stage::Act {
            return None;
        }
        Some(
            self.workflows
                .entry(workflow_id.to_string())
                .or_insert_with(|| WorkflowStartRecord {
                    workflow_id: workflow_id.to_string(),
                    span_id: format!("span_{}", uuid::Uuid::now_v7()),
                    stage_span_id: active.handle.span_id.clone(),
                    trace_id: active.handle.trace_id.clone(),
                    start_time: crate::langfuse::tracer::event_builder::now_rfc3339(),
                    plan: plan.to_string(),
                    parent_observation_id: active.handle.parent_observation_id.clone(),
                }),
        )
    }

    pub(crate) fn on_workflow_end(
        &mut self,
        workflow_id: &str,
        agents_spawned: usize,
        tool_calls: usize,
    ) -> Option<WorkflowEndRecord> {
        let start = self.workflows.remove(workflow_id)?;
        Some(WorkflowEndRecord {
            start,
            agents_spawned,
            tool_calls,
        })
    }

    pub(crate) fn take_workflows_for_stage(
        &mut self,
        stage_span_id: &str,
    ) -> Vec<WorkflowStartRecord> {
        let workflow_ids: Vec<String> = self
            .workflows
            .iter()
            .filter(|(_, record)| record.stage_span_id == stage_span_id)
            .map(|(workflow_id, _)| workflow_id.clone())
            .collect();
        workflow_ids
            .into_iter()
            .filter_map(|workflow_id| self.workflows.remove(&workflow_id))
            .collect()
    }

    pub(crate) fn close_stage_once(&mut self, span_id: &str) -> bool {
        self.closed_stage_spans.insert(span_id.to_string())
    }
}

#[cfg(test)]
#[path = "stages_test.rs"]
mod tests;
