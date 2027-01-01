use crate::langfuse::tracer::event_builder::VERSION;
use crate::langfuse::tracer::registry::{self, GateEvent, Ownership};
use crate::langfuse::tracer::stages::StageHandle;
use crate::langfuse::tracer::LangfuseTracer;
use langfuse_client::types::ObservationLevel;
use langfuse_client::{IngestionEvent, ObservationBody, ObservationType};
use peri_agent::agent::events::{Stage, StageStatus};

impl LangfuseTracer {
    // ── SubAgent 身份注册表(registry)入口 ────────────────────────────────────

    /// 注入主 agent 身份(bridge1 构造时调用;bridge2/workflow 不注入 → None fallback)
    pub(crate) fn set_main_agent_id(&mut self, id: String) {
        self.subagent.set_main_agent_id(id);
    }

    /// 内容事件归属:返回 (归属域, parent observation id)。
    /// 归属链:该 agent 的活跃 stage span → 该 agent 的 AGENT obs → 主 agent obs。
    /// None = 未知 agent(未注册且非主)→ 调用方走注册闸门/跳过,禁止挂主 agent。
    pub(super) fn content_owner(&self, agent_id: &str) -> Option<(Ownership, String)> {
        if let Some(h) = self.stages.active_handle(agent_id) {
            let owner = match self.subagent.ownership(agent_id) {
                Ownership::Subagent => Ownership::Subagent,
                _ => Ownership::Main,
            };
            return Some((owner, h.span_id.clone()));
        }
        self.agent_owner(agent_id)
    }

    // 各阶段互为兄弟节点。即使先前阶段漏发结束事件，也不能将其当成父节点。
    fn agent_owner(&self, agent_id: &str) -> Option<(Ownership, String)> {
        if let Some(obs) = self.subagent.observation_id_of(agent_id) {
            return Some((Ownership::Subagent, obs));
        }
        if self.subagent.is_main_agent(agent_id) {
            return Some((Ownership::Main, self.agent_observation_id.clone()));
        }
        None
    }

    /// generation 的 parent:该 agent 的活跃 stage → 该 agent 的 AGENT obs → 主 agent obs。
    /// None = 未知 agent(禁止降级主 agent)。
    pub(super) fn llm_parent(&self, agent_id: &str) -> Option<String> {
        if let Some(h) = self.stages.active_handle(agent_id) {
            return Some(h.span_id.clone());
        }
        if let Some(obs) = self.subagent.observation_id_of(agent_id) {
            return Some(obs);
        }
        if self.subagent.is_main_agent(agent_id) {
            return Some(self.agent_observation_id.clone());
        }
        None
    }

    /// bridge 的 StageStarted 分支入口:按事件 agent_id 决策 parent。
    /// 未知 agent → 入注册闸门缓存(等 Start join 后重放)或跳过;返回 None 时
    /// bridge 不创建 stage handle。乱序重放产生的 handle 存入
    /// `replayed_stage_handles`,由 StageEnded 分支领取。
    pub(crate) fn on_stage_start_gated(
        &mut self,
        agent_id: &str,
        stage: Stage,
        attempt_id: &str,
    ) -> Option<StageHandle> {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return None;
        }
        let parent = match self.agent_owner(agent_id) {
            Some((_, p)) => p,
            None => {
                self.subagent.try_gate(GateEvent::StageStarted {
                    agent_id: agent_id.to_string(),
                    stage,
                    attempt_id: attempt_id.to_string(),
                });
                return None;
            }
        };
        let (handle, replaced) =
            self.stages
                .on_stage_start(agent_id, stage, &self.trace_id, attempt_id, &parent);
        // 旧 stage 被覆盖:立即补发其合并 SpanCreate(subagent 的 reason/act
        // 快速切换时旧 stage 的 StageEnded 可能因乱序/重放丢失,不补发则
        // 工具 batch 的 parent 悬空,整批工具调用沦为孤儿)。
        if let Some(old) = replaced {
            self.emit_stage_span_close(&old, StageStatus::Done, None);
        }
        // 子内容事件时刻刷新(AGENT obs close 的 end_time 取 max)
        if self.subagent.ownership(agent_id) == Ownership::Subagent {
            self.subagent
                .touch_content_time(agent_id, &handle.start_time);
        }
        // 工具批次归属 Act 阶段:ToolStart 先于 StageStarted(Act) 到达时,
        // batch parent 冻结在旧 stage(stage-reason),Act 开始后重挂到 stage-act
        if stage == Stage::Act {
            match self.subagent.ownership(agent_id) {
                Ownership::Main => self.tool_batch.on_act_stage_start(&handle.span_id),
                Ownership::Subagent => {
                    self.subagent
                        .tool_batch_mut(agent_id)
                        .on_act_stage_start(&handle.span_id);
                }
                Ownership::Unknown => {}
            }
        }
        Some(handle)
    }

    pub(crate) fn gate_stage_end(&mut self, agent_id: &str, status: StageStatus) -> bool {
        self.sampling.should_emit(&self.trace_id, &self.session_id)
            && self.agent_owner(agent_id).is_none()
            && self.subagent.try_gate(GateEvent::StageEnded {
                agent_id: agent_id.to_owned(),
                status,
            })
    }

    /// StageEnded 分支领取乱序重放的 stage handle(active_stage 未命中时)
    pub(crate) fn take_replayed_stage_handle(&mut self, agent_id: &str) -> Option<StageHandle> {
        self.replayed_stage_handles.remove(agent_id)
    }

    #[cfg(test)]
    pub(crate) fn on_subagent_start(
        &mut self,
        parent_agent_id: &str,
        child_agent_id: &str,
        agent_name: &str,
        is_background: bool,
    ) {
        self.on_subagent_start_with_call_id(
            parent_agent_id,
            child_agent_id,
            agent_name,
            is_background,
            None,
        );
    }

    /// SubagentStart：join 成功后仅缓存身份、开始时间、输入及 parent，
    /// 并重放该 child 被注册闸门缓存的内容事件。结束双信号齐备或 turn-end 兜底时，
    /// 一次导出含开始和结束时间的完整 ObservationCreate，不导出 open 观测。
    pub(crate) fn on_subagent_start_with_call_id(
        &mut self,
        parent_agent_id: &str,
        child_agent_id: &str,
        agent_name: &str,
        is_background: bool,
        parent_tool_call_id: Option<&str>,
    ) {
        // 子 agent 的 thread id 就是 child_agent_id。采样时先确认这次 Start
        // 有效，防止旧事件重建已停止的指标归属，或覆盖恢复后新一轮的登记。
        let sampled = self.sampling.should_emit(&self.trace_id, &self.session_id);
        let outcome = sampled.then(|| {
            self.subagent.on_subagent_start_with_call_id(
                parent_agent_id,
                child_agent_id,
                agent_name,
                is_background,
                parent_tool_call_id,
            )
        });
        if matches!(outcome, Some(registry::SubagentStartOutcome::Duplicate)) {
            return;
        }
        // 未采样时仍需登记指标，后台子 agent 的登记随其自身 stop 清理。
        let parent = sampled.then(|| self.trace_id.clone());
        let registry = self.session.turn_traces();
        if is_background {
            registry.register_outliving_turn(child_agent_id, &self.trace_id, parent.as_deref());
        } else {
            registry.register(child_agent_id, &self.trace_id, parent.as_deref());
        }

        if let Some(outcome) = outcome {
            self.handle_join_outcome(outcome);
        }
    }

    /// SubagentStop:两信号齐备时导出完整 AGENT observation 并 flush。
    pub(crate) fn on_subagent_stop(
        &mut self,
        parent_agent_id: &str,
        child_agent_id: &str,
        result: &str,
        is_error: bool,
    ) {
        // 先清理子 agent 的指标归属登记（compare-and-remove，不误删后一 turn），
        // 再按采样早退：无论是否采样，子 agent 结束后都不再复用本 turn trace。
        self.session
            .turn_traces()
            .clear(child_agent_id, &self.trace_id);

        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        if let Some(closed) =
            self.subagent
                .on_subagent_stop(parent_agent_id, child_agent_id, result, is_error)
        {
            self.emit_subagent_close(closed);
        }
    }

    /// 处理 join 结果：保留注册表中的开始快照，重放 gate 事件并按需关闭。
    pub(super) fn handle_join_outcome(&mut self, outcome: registry::SubagentStartOutcome) {
        let registry::SubagentStartOutcome::Joined {
            obs: _,
            replayed,
            immediately_close,
        } = outcome
        else {
            return; // Pending / Duplicate 无 obs 动作
        };
        for ev in replayed {
            match ev {
                GateEvent::StageStarted {
                    agent_id,
                    stage,
                    attempt_id,
                } => {
                    if let Some(h) = self.on_stage_start_gated(&agent_id, stage, &attempt_id) {
                        // 乱序重放:bridge 的 active_stage 未参与,handle 由 StageEnded 领取
                        self.replayed_stage_handles.insert(agent_id, h);
                    }
                }
                GateEvent::StageEnded { agent_id, status } => {
                    if let Some(handle) = self.take_replayed_stage_handle(&agent_id) {
                        self.on_stage_end(&agent_id, &handle, status);
                    }
                }
                GateEvent::CompactStarted {
                    agent_id,
                    strategy,
                    trigger,
                } => {
                    self.on_agent_compact_start(&agent_id, strategy, trigger);
                }
                GateEvent::CompactEnded { agent_id, info } => {
                    self.on_agent_compact_end(&agent_id, *info);
                }
                GateEvent::LlmCallStart {
                    agent_id,
                    step,
                    input,
                } => {
                    // 重放使用闸门里已冻结的来源，不重新计费、不再克隆原文
                    self.on_llm_start_snapshot_inner(&agent_id, step, input);
                }
                GateEvent::LlmRequestPayload {
                    agent_id,
                    step,
                    input,
                } => {
                    self.generation
                        .on_llm_request_payload(&agent_id, step, input);
                }
                GateEvent::ToolStart {
                    agent_id,
                    tool_call_id,
                    name,
                    input,
                } => {
                    self.on_tool_start_inner(&agent_id, &tool_call_id, &name, &input);
                }
                GateEvent::ToolEnd {
                    agent_id,
                    tool_call_id,
                    output,
                    is_error,
                } => {
                    self.on_tool_end_inner(&agent_id, &tool_call_id, &output, is_error);
                }
            }
        }
        if let Some(closed) = immediately_close {
            self.emit_subagent_close(closed);
        }
    }

    /// AGENT obs 关闭：仅导出一次包含完整输入、输出和时间的 ObservationCreate。
    /// end 时刻 = Stop 时刻;output = Stop result(空则父工具 deferred_output)。
    pub(super) fn emit_subagent_close(&mut self, closed: registry::ClosedSubagent) {
        // 兜底:关闭该 subagent 仍活跃的 stage(StageEnded 可能因事件流截断/
        // 乱序丢失,span 不发送则工具 batch 的 parent 悬空成孤儿;subagent
        // 关闭后不可能再有新 stage,立即补发是安全的)。
        if let Some(handle) = self.stages.take_active(&closed.agent_id) {
            self.emit_stage_span_close(&handle, StageStatus::Done, None);
        }
        if let Some(handle) = self.replayed_stage_handles.remove(&closed.agent_id) {
            self.emit_stage_span_close(&handle, StageStatus::Done, None);
        }
        // Stop 在子事件排空后交付，缺失的 LlmCallEnd 只对这个子任务做兜底。
        let fallback = super::turn_fallback::GenerationFallbackStatus::for_outcome(
            &peri_acp_types::session::AttemptTelemetryOutcome::Completed,
        );
        self.close_abandoned_generations(&fallback, &fallback.error_class, |agent| {
            agent == closed.agent_id
        });
        // 先 flush child 的工具批次(工具 span 挂在 child 的 batch/stage 下)
        self.emit_tools_flush(closed.flush);
        let level = if closed.is_error {
            Some(ObservationLevel::Error)
        } else {
            None
        };
        // 成功/失败统一写 text(成功不再丢 output);错误时附加 error_class
        // 与 error_message(实际错误正文,截断防超大)
        let mut output = serde_json::json!({"text": closed.output});
        if closed.is_error {
            output["error_class"] = serde_json::json!("subagent_failure");
            output["error_message"] =
                serde_json::json!(closed.output.chars().take(2_000).collect::<String>());
            output["error_schema_version"] = serde_json::json!(2);
        }
        // 子 Agent 观测仍归同一 trace；metadata 记录该 tracer 的执行身份。
        let mut metadata = serde_json::json!({
            "is_synthetic": false,
            "was_sampled": true,
            "attempt_id": self.attempt_id.as_str(),
            // 子 Agent 的 thread 身份，用于跨 trace 关联该子会话产生的观测
            "child_thread_id": closed.agent_id,
        });
        if let Some((_, call_id)) = self.subagent.invocation_key_of(&closed.agent_id) {
            metadata["parent_tool_call_id"] = serde_json::json!(call_id);
        }
        if let Some(reason) = &closed.incomplete_reason {
            metadata["incomplete_reason"] = serde_json::json!(format!("{:?}", reason));
        }
        let body = ObservationBody {
            id: Some(closed.observation_id),
            trace_id: Some(self.trace_id.clone()),
            r#type: ObservationType::Agent,
            name: Some(format!("subagent-{}", closed.agent_name)),
            start_time: Some(closed.start_time),
            end_time: Some(closed.stop_time),
            completion_start_time: None,
            parent_observation_id: Some(closed.parent_observation_id),
            input: closed.input,
            output: Some(output),
            metadata: Some(metadata),
            model: None,
            model_parameters: None,
            usage: None,
            level,
            status_message: None,
            version: Some(VERSION.to_string()),
            environment: None,
            session_id: Some(self.session_id.clone()),
        };
        let event = IngestionEvent::ObservationCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: crate::langfuse::tracer::event_builder::now_rfc3339(),
            body,
            metadata: None,
        };
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*self.session,
            event,
            &self.trace_id,
            "SubAgent ObservationCreate",
        );
    }
}
