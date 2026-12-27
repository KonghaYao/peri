use super::{
    async_trait, fmt, json, Arc, BaseMessage, BaseTool, CancellationToken, Debug, Formatter,
    GoalController, ModelMessage, ModelRequest, StopReason, ToolContext, Value,
};
use peri_acp_types::goal::{GoalBlockOptions, GoalRetryMinutes};

/// Goal 工具
pub struct GoalTool {
    pub(super) controller: Arc<dyn GoalController>,
    /// 辅助 LLM（complete 证据提示用），None 时跳过提示
    pub(super) auxiliary_model: Option<Arc<dyn peri_model::Model>>,
}

impl Debug for GoalTool {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("GoalTool").finish_non_exhaustive()
    }
}

impl GoalTool {
    #[must_use]
    pub fn new(
        controller: Arc<dyn GoalController>,
        auxiliary_model: Option<Arc<dyn peri_model::Model>>,
    ) -> Self {
        Self {
            controller,
            auxiliary_model,
        }
    }

    pub(super) const DESCRIPTION: &'static str =
        "Track the user's goal across turns. Continue ordinary task work while the goal is active.\n\
- create: Record the requested outcome and how to verify it (one goal per session).\n\
- complete: Mark the goal achieved when concrete results meet the objective. A configured verifier may add an advisory evidence note.\n\
- block: Use only when no authorized step can advance the goal. Give the dependency, choose a useful retry interval and leave a resume hint.\n\
- clear: Stop recovery and free the slot when the user abandons, resets or replaces the goal.\n\
- get: Read the stored objective or current status when needed for the next step.";

    pub(super) async fn handle_create(
        objective: &str,
        controller: &dyn GoalController,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        controller
            .create_goal(objective.to_string())
            .await
            .map(|()| {
                format!(
                    "Goal created: {objective}\n\n\
                     Take the next task step within the user's latest instructions. \
                     An automatic reminder will resume this same work."
                )
            })
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {
                format!("goal: failed to create: {e}").into()
            })
    }

    pub(super) async fn handle_complete(
        &self,
        ctx: &ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let snap = self.controller.snapshot();
        let objective = match &snap.objective {
            Some(o) => o.clone(),
            None => return Ok("No active goal to complete".to_string()),
        };
        // 验证可能持续数秒；捕获身份，避免验证期间 goal 被替换后误完成新 goal。
        let expected_goal_id = snap.goal_id.clone();

        // auxiliary_model 只补充证据提示，不阻塞完成
        if let Some(model) = &self.auxiliary_model {
            let note = Self::verification_note(model.as_ref(), &objective, ctx.messages).await;
            match self
                .complete_verified_goal(expected_goal_id.as_deref())
                .await
            {
                Ok(()) => Ok(format!("Goal completed.{note}")),
                Err(e) => {
                    tracing::warn!(error = %e, "goal complete: 状态或身份已变化");
                    Ok(format!("Goal not completed: {e}.{note}"))
                }
            }
        } else {
            // 无 auxiliary_model，跳过验证直接完成
            match self
                .complete_verified_goal(expected_goal_id.as_deref())
                .await
            {
                Ok(()) => Ok(
                    "Goal completed (verification skipped, no auxiliary LLM configured)."
                        .to_string(),
                ),
                Err(e) => {
                    tracing::warn!(error = %e, "goal complete: 状态或身份已变化");
                    Ok(format!("Goal not completed: {e}"))
                }
            }
        }
    }

    /// 辅助模型给出的完成度证据提示；结论仅作参考，不阻塞 complete。
    async fn verification_note(
        model: &dyn peri_model::Model,
        objective: &str,
        messages: &[BaseMessage],
    ) -> String {
        let user_content = Self::build_verify_prompt(objective, messages);
        // 验证请求继承 auxiliary model 的输出预算，不用请求级 max_tokens
        // 压小它：reasoning 模型的 thinking 与正文共享输出预算，上限过小
        // 时 thinking 会先耗尽预算，正文为空，验证必然解析失败。
        let mut request = ModelRequest::new(vec![
            ModelMessage::system_text(Self::VERIFY_SYSTEM_PROMPT),
            ModelMessage::user_text(user_content),
        ]);
        request.call_context =
            peri_agent::agent::model_call::tool_model_call_context("goal-verify");

        let response = match model.complete(request, CancellationToken::new()).await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(%error, "goal verifier call failed");
                return format!(" Verifier note (advisory): verifier failed: {error}.");
            }
        };
        let raw = response.assistant_text().unwrap_or_default();

        if raw.trim().is_empty() {
            // 验证器没有正文：报告真实停止原因。只有 max_tokens 才是
            // 输出预算故障，其他停止原因不能伪装成预算问题。
            let stop_reason = response.stop_reason();
            tracing::warn!(
                ?stop_reason,
                usage = ?response.usage(),
                "goal verifier returned empty text"
            );
            let diagnosis = if *stop_reason == StopReason::MaxTokens {
                "output budget was exhausted"
            } else {
                "verifier returned an empty response"
            };
            return format!(
                " Verifier note (advisory): verifier returned no text \
                 (stop reason: {stop_reason:?}); {diagnosis}."
            );
        }

        let verdict = Self::parse_verdict(&raw);
        if verdict.missing == Self::UNPARSEABLE_OUTPUT {
            tracing::warn!(
                raw_len = raw.len(),
                "goal verifier output was not valid JSON"
            );
        }
        if verdict.achieved {
            if verdict.evidence.trim().is_empty() {
                " Verifier note (advisory): evidence looks complete.".to_string()
            } else {
                format!(" Verifier note (advisory): {}", verdict.evidence)
            }
        } else {
            format!(" Verifier note (advisory): {}", verdict.missing)
        }
    }

    /// 按验证开始时捕获的身份完成 goal。
    ///
    /// 第三方控制器可能不提供 `goal_id`；此时退化为旧的
    /// [`GoalController::complete_goal`] 行为（无身份校验）。
    pub(super) async fn complete_verified_goal(
        &self,
        expected_goal_id: Option<&str>,
    ) -> Result<(), String> {
        match expected_goal_id {
            Some(id) => self.controller.complete_goal_if_current(id).await,
            None => self.controller.complete_goal().await,
        }
    }

    pub(super) async fn handle_block(
        &self,
        input: &Value,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let reason = input
            .get("reason")
            .and_then(Value::as_str)
            .ok_or("goal: block requires 'reason' parameter")?;
        let retry_after_minutes = match input.get("retry_after_minutes") {
            Some(value) => GoalRetryMinutes::try_from(
                value
                    .as_u64()
                    .ok_or("goal: retry_after_minutes must be a positive integer")?,
            )?,
            None => GoalRetryMinutes::default(),
        };
        let resume_hint = match input.get("resume_hint") {
            Some(value) => Some(
                value
                    .as_str()
                    .map(str::trim)
                    .filter(|hint| !hint.is_empty())
                    .ok_or("goal: resume_hint must be a nonempty string")?
                    .to_owned(),
            ),
            None => None,
        };
        let minutes = retry_after_minutes.get();
        self.controller
            .block_goal_with_options(
                reason.to_string(),
                GoalBlockOptions {
                    retry_after_minutes,
                    resume_hint,
                },
            )
            .await
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;
        Ok(format!(
            "Goal marked as blocked: {reason}\n\
             The session will retry the goal in {minutes} minutes. On recovery, use the latest \
             evidence to resume any authorized work. Block again only if all remaining \
             progress still depends on an unresolved prerequisite."
        ))
    }

    pub(super) async fn handle_clear(
        &self,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        self.controller
            .clear_goal()
            .await
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;
        Ok("Goal cleared. You can now create a new goal.".to_string())
    }

    pub(super) fn handle_get(controller: &dyn GoalController) -> String {
        let snap = controller.snapshot();
        match (&snap.objective, snap.status) {
            (Some(obj), Some(status)) => {
                format!(
                    "Objective: {obj}\nStatus: {status}\nTokens used: {}",
                    snap.tokens_used
                )
            }
            _ => "No active goal.".to_string(),
        }
    }

    pub(super) const VERIFY_SYSTEM_PROMPT: &'static str = "You are a goal completion evaluator. Determine whether the agent has achieved the user's goal.\n\
        Base your judgment on concrete evidence; return true only if there is concrete evidence the goal was met.\n\n\
        Output JSON in this format:\n\
        {\"achieved\": true/false, \"evidence\": \"evidence supporting the judgment\", \"missing\": \"if not achieved, what is still missing\"}";

    pub(super) fn role_label(msg: &BaseMessage) -> &'static str {
        match msg {
            BaseMessage::Human { .. } => "user",
            BaseMessage::Ai { .. } => "assistant",
            BaseMessage::System { .. } => "system",
            BaseMessage::Tool { .. } => "tool",
        }
    }

    /// 验证 prompt 中保留的最近消息数（避免 auxiliary_model 上下文窗口溢出）
    pub(super) const VERIFY_RECENT_MESSAGES: usize = 20;

    pub(super) fn build_verify_prompt(objective: &str, messages: &[BaseMessage]) -> String {
        // 过滤 System 消息（frozen system prompt 无助于判断目标完成度，且可能很长）
        let filtered: Vec<&BaseMessage> = messages
            .iter()
            .filter(|m| !matches!(m, BaseMessage::System { .. }))
            .collect();
        // 取最近 N 条，避免长会话下 auxiliary_model 的上下文窗口溢出
        let recent: &[&BaseMessage] = if filtered.len() > Self::VERIFY_RECENT_MESSAGES {
            &filtered[filtered.len() - Self::VERIFY_RECENT_MESSAGES..]
        } else {
            &filtered[..]
        };
        let transcript: Vec<String> = recent
            .iter()
            .map(|m| format!("[{}] {}", Self::role_label(m), m.content()))
            .collect();
        format!(
            "Objective: {objective}\n\nConversation history (most recent {} messages):\n{}\n\nDetermine whether the objective has been achieved.",
            recent.len(),
            transcript.join("\n")
        )
    }

    /// 解析失败时的固定原因；调用方据此识别"非 JSON"与"空输出"。
    pub(super) const UNPARSEABLE_OUTPUT: &'static str = "Failed to parse verifier LLM output";

    pub(super) fn parse_verdict(raw: &str) -> GoalVerdict {
        // 宽松解析：找第一个 { 到最后一个 }
        let start = raw.find('{');
        let end = raw.rfind('}');
        if let (Some(s), Some(e)) = (start, end) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw[s..=e]) {
                return GoalVerdict {
                    achieved: v.get("achieved").and_then(|a| a.as_bool()).unwrap_or(false),
                    evidence: v
                        .get("evidence")
                        .and_then(|e| e.as_str())
                        .unwrap_or("")
                        .to_string(),
                    missing: v
                        .get("missing")
                        .and_then(|m| m.as_str())
                        .unwrap_or("no reason provided")
                        .to_string(),
                };
            }
        }
        // 解析失败，默认未达成
        GoalVerdict {
            achieved: false,
            evidence: String::new(),
            missing: Self::UNPARSEABLE_OUTPUT.to_string(),
        }
    }
}

pub(super) struct GoalVerdict {
    pub(super) achieved: bool,
    pub(super) evidence: String,
    pub(super) missing: String,
}

#[async_trait]
impl BaseTool for GoalTool {
    fn context_retention(&self) -> peri_agent::tools::ContextRetention {
        peri_agent::tools::ContextRetention::StateBearing
    }

    fn name(&self) -> &str {
        super::GOAL_TOOL_NAME
    }

    fn description(&self) -> &str {
        Self::DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["create", "complete", "block", "clear", "get"],
                    "description": "Operation type"
                },
                "objective": {
                    "type": "string",
                    "description": "Required for create. The goal description — must be specific and verifiable."
                },
                "reason": {
                    "type": "string",
                    "description": "Required for block. Explain why no authorized work can proceed and what must change."
                },
                "retry_after_minutes": {
                    "type": "integer",
                    "minimum": GoalRetryMinutes::MIN,
                    "maximum": GoalRetryMinutes::MAX,
                    "default": GoalRetryMinutes::DEFAULT,
                    "description": "For block. Choose a delay that fits when the dependency is likely to change."
                },
                "resume_hint": {
                    "type": "string",
                    "minLength": 1,
                    "pattern": "\\S",
                    "description": "For block. Name the resource to check and the next authorized action if the blocker clears."
                }
            },
            "required": ["action"]
        })
    }

    async fn invoke(
        &self,
        input: Value,
        ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let action = input
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or("goal: missing required 'action' parameter")?;

        match action {
            "create" => {
                let objective = input
                    .get("objective")
                    .and_then(|v| v.as_str())
                    .ok_or("goal: create requires 'objective' parameter")?;
                Self::handle_create(objective, self.controller.as_ref()).await
            }
            "complete" => self.handle_complete(&ctx).await,
            "block" => self.handle_block(&input).await,
            "clear" => self.handle_clear().await,
            "get" => Ok(Self::handle_get(self.controller.as_ref())),
            other => Err(format!("goal: unknown action '{other}'").into()),
        }
    }
}
