//! workflow agent 执行体的自由辅助函数。
//!
//! 从 `workflow_agent_executor` 拆出以满足 STD-SIZE-001；由父模块
//! `pub(super) use workflow_agent_helpers::*` 重导出，保持既有导入路径不变。

use std::sync::Arc;

use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session::MessageKind;
use peri_acp_types::session::MessageSource;
use peri_acp_types::session::QueuedMessage;
use peri_acp_types::skills::SkillToolAccess;
use peri_acp_types::workflow::AgentRunParams;
use peri_acp_types::workflow::AgentRunResult;
use tracing::warn;

use crate::agent::model_bridge::AgentModelBridge;
use crate::middleware::chain::MiddlewareChain;

/// 父会话任务面板使用的子运行展示名。
pub(crate) fn subagent_agent_name(params: &AgentRunParams) -> String {
    params
        .label
        .clone()
        .or_else(|| params.agent_type.clone())
        .unwrap_or_else(|| "workflow-agent".into())
}

/// 把执行结果投影为父会话任务面板的 Stopped 摘要与失败位。
pub(crate) fn subagent_stop_summary(result: &AgentRunResult) -> (String, bool) {
    const MAX_SUMMARY_CHARS: usize = 200;
    match result {
        AgentRunResult::Ok { output, .. } => {
            let summary = match output {
                serde_json::Value::String(text) if !text.is_empty() => text.clone(),
                serde_json::Value::String(_) => "completed".into(),
                other => {
                    let rendered = other.to_string();
                    let truncated: String = rendered.chars().take(MAX_SUMMARY_CHARS).collect();
                    if truncated.is_empty() {
                        "completed".into()
                    } else {
                        truncated
                    }
                }
            };
            (summary, false)
        }
        AgentRunResult::Skipped => ("skipped".into(), false),
        AgentRunResult::Dead { detail, reason, .. } => (
            detail
                .clone()
                .or_else(|| reason.clone())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "Workflow agent failed".into()),
            true,
        ),
    }
}

/// 启动 workflow agent 前的初始指令入队。
///
/// 接纳失败必须让本次任务失败：没有初始指令的运行只会走完空循环并被报告为成功。
pub(crate) async fn enqueue_workflow_initial_prompt(
    queue: &crate::session::MessageQueue,
    prompt: &str,
) -> Result<(), String> {
    queue
        .enqueue_sent(QueuedMessage::new(
            MessageKind::Prompt,
            MessageSource::UserInput,
            BaseMessage::human(prompt.to_owned()),
        ))
        .await
        .map(|_| ())
        .map_err(|error| {
            warn!(%error, "workflow agent prompt enqueue failed");
            format!("workflow initial prompt could not be admitted to the thread MQ: {error}")
        })
}

/// 初始指令未接纳时的任务终态：失败，绝不继续运行。
pub(crate) fn initial_prompt_enqueue_failure(
    detail: String,
    started_at: std::time::Instant,
    observation: &crate::agent::workflow::agent::observation::WorkflowObservation,
) -> peri_acp_types::workflow::AgentRunResult {
    peri_acp_types::workflow::AgentRunResult::Dead {
        scope_close_incomplete: false,
        reason: Some("initial-prompt-enqueue-failed".into()),
        detail: Some(detail),
        duration_ms: Some(started_at.elapsed().as_millis() as u64),
        token_count: observation.snapshot().reported_output_tokens(),
    }
}

/// 结清 workflow 子会话作用域（幂等）。
///
/// workflow agent 的 session 使用独立取消令牌，父会话关闭不会级联到它；
/// 若不在本 run 收尾时结清，其 workspace 任务作用域与外部执行证据会一直
/// 保留在会话 MCP 池绑定中，父会话关闭将被 `verify_environment_close` 以
/// `Incomplete: child ... resources or required messages unfinished` 拒绝
/// （-32010），且父会话停在半关闭态，重试也无法成功。
///
/// 返回是否结清。失败只记录：run 结果已产出，清理不完整不得改写结果语义，
/// 但调用方据此把 child 终态降级为失败，不把未释放资源的执行记成正常完成。
pub(crate) async fn close_session_scope(
    session: &Arc<crate::session::Session>,
    session_id: &str,
) -> bool {
    match crate::session::subagent::close_subagent_session_scope(session.clone()).await {
        Ok(()) => true,
        Err(error) => {
            warn!(
                session_id = %session_id,
                %error,
                "workflow agent session scope close incomplete"
            );
            false
        }
    }
}

pub(crate) async fn await_workflow_forwarder(
    event_bus: Arc<crate::agent::events_v2::EventBus>,
    handle: tokio::task::JoinHandle<()>,
) -> Result<(), peri_acp_types::session::ExecutionFailure> {
    drop(event_bus);
    handle.await.map_err(|_| {
        peri_acp_types::session::ExecutionFailure::internal(
            "Workflow agent event forwarding failed",
        )
    })
}

/// 工作流与 agent.md 的工具名匹配沿用 subagent 的大小写无关语义。
/// 单独的 `*` 表示保留全部候选工具；随后仍由 disallowedTools 过滤。
pub(crate) fn tool_name_in(names: &[String], tool_name: &str) -> bool {
    use peri_acp_types::builtin_mcp;

    // 只按注册表归一 builtin，外部 MCP 工具保留完整身份。两侧都归一，
    // 让旧 agent.md 声明与模型面的 effective name 表达同一能力边界。
    let original = builtin_mcp::original_tool_name_of_effective(tool_name).unwrap_or(tool_name);
    matches!(names, [wildcard] if wildcard == "*")
        || names.iter().any(|name| {
            name.eq_ignore_ascii_case(tool_name)
                || builtin_mcp::original_tool_name_of_effective(name)
                    .unwrap_or(name)
                    .eq_ignore_ascii_case(original)
        })
}

/// 构造 workflow agent 的模型边界（M4）。
///
/// base system 为按 workflow 能力投影后的冻结输入；动态贡献**在每次
/// `ModelRequest` 构造时**从同一条链读取（`before_agent` 已填充缓存），组合
/// 统一走 `combine_system_prompt_with_dynamic`（M1 权威，分隔符与 reserved
/// marker 校验不在此重复实现）。
pub(crate) fn workflow_model_bridge(
    base_model: Arc<dyn peri_model::Model>,
    system_prompt: String,
    external_instructions: Option<Arc<str>>,
    environment_prompt: Option<Arc<str>>,
    legacy_embedded_instructions: bool,
    chain: Arc<MiddlewareChain>,
    session_id: &str,
) -> Box<dyn crate::agent::react::ReactLLM + Send + Sync> {
    let contribution_chain = Arc::clone(&chain);
    Box::new(
        AgentModelBridge::from_arc(base_model)
            .with_system(system_prompt)
            .with_external_instructions(external_instructions)
            .with_environment_prompt(environment_prompt)
            .with_legacy_prompt_provenance(legacy_embedded_instructions, true)
            .with_system_contribution_provider(Arc::new(move || {
                contribution_chain.collect_prompt_contributions()
            }))
            .with_session_id(session_id),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn select_workflow_system_prompt(
    definition: Option<&crate::agent::workflow::factory::WorkflowAgentDefinition>,
    frozen_default: Option<&str>,
    agent_prompt_builder: &crate::agent::workflow::factory::WorkflowAgentPromptBuilder,
    fallback: &crate::agent::workflow::factory::WorkflowSystemPromptFallback,
    cwd: &str,
    date: Option<&str>,
    language: Option<&str>,
    skill_access: SkillToolAccess,
) -> String {
    match definition {
        Some(definition) => agent_prompt_builder(
            definition.prompt_overrides.as_ref(),
            cwd,
            date,
            language,
            skill_access,
        ),
        None => frozen_default
            .filter(|_| skill_access == SkillToolAccess::Full)
            .map(str::to_owned)
            .unwrap_or_else(|| fallback(cwd, date, language, skill_access)),
    }
}
