use super::{
    async_trait, BaseTool, InvocationOrigin, InvocationTarget, NotExecutedCause,
    SessionInvocationOutcome, SessionInvocationService, WorkflowToolCall, WorkflowToolErrorCode,
    WorkflowToolInvoker, WorkflowToolOutcome,
};

// ─── 脚本工具调用通道（issue #407）：宿主侧实现 ─────────────────────────────
//
// 脚本只给 effective 名与对象参数；本实现负责解析、审批与执行（同一 canonical
// 管线），并把结果事实映射成脚本错误码。不写 outcome store、不重复 schema 校验。

#[async_trait]
impl WorkflowToolInvoker for SessionInvocationService {
    async fn invoke_tool(&self, call: WorkflowToolCall) -> WorkflowToolOutcome {
        let tool = call.tool_name.clone();
        let Some(bridge) = self.resolve_visible_effective(&call.tool_name) else {
            return WorkflowToolOutcome::error(
                WorkflowToolErrorCode::ToolNotFound,
                tool,
                format!(
                    "tool '{}' is not visible in this session (unknown or ambiguous effective name)",
                    call.tool_name
                ),
            );
        };
        let (Some(server_id), Some(wire_tool_name)) = (
            bridge.mcp_server_name().map(str::to_string),
            bridge.mcp_tool_name().map(str::to_string),
        ) else {
            return WorkflowToolOutcome::error(
                WorkflowToolErrorCode::ToolNotFound,
                tool,
                "resolved tool has no MCP server/tool identity",
            );
        };
        // alias 归一复用 canonical `normalize_params`（传入解析出的 bridge）；这里
        // 不重复 schema 校验（归 MCP 服务端）。
        let normalized = peri_agent::tools::invocation::normalize_params(
            serde_json::Value::Object(call.arguments),
            Some(&bridge as &dyn BaseTool),
        );
        let serde_json::Value::Object(arguments) = normalized else {
            return WorkflowToolOutcome::error(
                WorkflowToolErrorCode::InvalidArguments,
                tool,
                "tool arguments must be a JSON object",
            );
        };
        let outcome = self
            .invoke_unrecorded(
                InvocationOrigin::Host {
                    namespace: "workflow".to_string(),
                    seq: call.seq,
                },
                InvocationTarget::Host {
                    server_id,
                    tool_name: wire_tool_name,
                    arguments,
                },
                call.cancel,
            )
            .await;
        map_workflow_tool_outcome(outcome, &tool)
    }
}

/// `SessionInvocationOutcome` → 脚本可见结果（不把未执行伪装成执行失败）。
pub(crate) fn map_workflow_tool_outcome(
    outcome: SessionInvocationOutcome,
    tool: &str,
) -> WorkflowToolOutcome {
    match outcome {
        SessionInvocationOutcome::Completed(raw) => {
            let text = raw_text_content(&raw);
            if raw.is_error() {
                let message = if text.is_empty() {
                    "tool returned an error result".to_string()
                } else {
                    text
                };
                return WorkflowToolOutcome::error_with_details(
                    WorkflowToolErrorCode::ToolError,
                    tool,
                    message,
                    raw.as_value().clone(),
                );
            }
            WorkflowToolOutcome::Ok {
                structured_content: raw.structured_content().cloned(),
                content: text,
            }
        }
        SessionInvocationOutcome::RemoteProtocolError(error) => {
            let details = serde_json::to_value(&error).ok();
            match details {
                Some(details) => WorkflowToolOutcome::error_with_details(
                    WorkflowToolErrorCode::ProtocolError,
                    tool,
                    error.message.clone(),
                    details,
                ),
                None => WorkflowToolOutcome::error(
                    WorkflowToolErrorCode::ProtocolError,
                    tool,
                    error.message,
                ),
            }
        }
        SessionInvocationOutcome::TaskAccepted(receipt) => {
            let details = serde_json::to_value(&receipt).ok();
            let message = format!(
                "MCP server accepted the call as a task ({}); this workflow version does not poll tasks",
                receipt.status
            );
            match details {
                Some(details) => WorkflowToolOutcome::error_with_details(
                    WorkflowToolErrorCode::TaskAccepted,
                    tool,
                    message,
                    details,
                ),
                None => {
                    WorkflowToolOutcome::error(WorkflowToolErrorCode::TaskAccepted, tool, message)
                }
            }
        }
        SessionInvocationOutcome::OutcomeUnknown { reason } => {
            WorkflowToolOutcome::error(WorkflowToolErrorCode::OutcomeUnknown, tool, reason)
        }
        SessionInvocationOutcome::NotExecuted { cause } => {
            WorkflowToolOutcome::error(workflow_tool_error_code(cause), tool, format!("{cause:?}"))
        }
    }
}

/// 未执行原因 → 脚本错误码（审批不可用 / 策略拒绝 / 取消 / 未执行四类显式分离）。
fn workflow_tool_error_code(cause: NotExecutedCause) -> WorkflowToolErrorCode {
    match cause {
        NotExecutedCause::ApprovalUnavailable(_) => WorkflowToolErrorCode::ApprovalUnavailable,
        NotExecutedCause::UserRejected
        | NotExecutedCause::PolicyDenied
        | NotExecutedCause::TargetRevoked
        | NotExecutedCause::CommitConsumed => WorkflowToolErrorCode::PolicyDenied,
        NotExecutedCause::CancelledBeforeCommit => WorkflowToolErrorCode::Cancelled,
        NotExecutedCause::TargetUnbound | NotExecutedCause::UntrustedOwner => {
            WorkflowToolErrorCode::NotExecuted
        }
    }
}

/// 结果正文的文本投影：只拼接 `content[].text`（图像 / 资源块经
/// `structuredContent` 或 `details` 保真承载，不在这里编造文本）。
fn raw_text_content(raw: &peri_acp_types::mcp_apps::RawCallToolResult) -> String {
    raw.content()
        .iter()
        .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}
