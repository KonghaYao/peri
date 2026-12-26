use super::super::{
    async_tasks, Arc, BashTool, CallToolRequestParams, CallToolResponse, CreateTaskResult,
    McpError, ToolContext, ToolExecutionStatus, WorkspaceMcpServer,
};

use super::WorkspaceLease;
impl WorkspaceMcpServer {
    pub(super) async fn call_owned_bash(
        &self,
        request: &CallToolRequestParams,
        client_supports_tasks: bool,
        owner: Option<&str>,
        thread_owner: Option<&str>,
        lease: Option<WorkspaceLease>,
    ) -> Result<CallToolResponse, McpError> {
        let tasks = self
            .shell_tasks
            .as_ref()
            .expect("owned Bash requires task owner");
        let arguments = request.arguments.as_ref();
        let background = arguments
            .and_then(|args| args.get("run_in_background"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if background {
            let command = arguments
                .and_then(|args| args.get("command"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| McpError::invalid_params("missing Bash command", None))?;
            let timeout_input = serde_json::Value::Object(arguments.cloned().unwrap_or_default());
            let timeout = async_tasks::parse_background_timeout(&timeout_input)
                .map_err(|error| McpError::invalid_params(error.to_string(), None))?;
            let task = tasks
                .spawn_owned_scoped(
                    command.into(),
                    self.cwd.clone(),
                    timeout,
                    owner,
                    thread_owner,
                    lease,
                )
                .await?;
            if client_supports_tasks {
                return Ok(CallToolResponse::Task(CreateTaskResult::new(task)));
            }
            let evidence = peri_agent::tools::ToolExecutionEvidence {
                status: ToolExecutionStatus::Running,
                task_id: Some(task.task_id.clone()),
                exit_code: None,
                output_ref: None,
                output_truncated: false,
            };
            return Ok(CallToolResponse::Complete(
                peri_mcp_common::result_mapping::with_execution(
                    rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
                        format!("Background shell task started.\ntask_id: {}", task.task_id),
                    )]),
                    Some(&evidence),
                ),
            ));
        }

        let input = serde_json::Value::Object(request.arguments.clone().unwrap_or_default());
        let callback = tasks.completion_callback_for_scope(
            owner.map(str::to_owned),
            thread_owner.map(str::to_owned),
        );
        let callback: peri_acp_types::tasks::OnBgCompleteFn = Arc::new(move |result, kind| {
            let _pinned = &lease;
            callback(result, kind)
        });
        let started_owner = tasks.clone();
        let started_operation_owner = owner.map(str::to_owned);
        let started_operation_thread_owner = thread_owner.map(str::to_owned);
        // 前景路径的工具实例**不带**缺省后台位：后台/前台判定已在上方完成，这里只提供
        // 前台执行能力与超时 promote（`false` 保持 `BashTool::new` 的缺省）。
        let bash = BashTool::new(&self.cwd)
            .with_task_manager(tasks.manager())
            .with_on_bg_complete(callback)
            .with_on_bg_started(Arc::new(move |task_id| {
                started_owner.track_promoted_scoped(
                    task_id,
                    started_operation_owner.as_deref(),
                    started_operation_thread_owner.as_deref(),
                );
            }));
        let result = match bash.execute(input, ToolContext::new(&[], &self.cwd)).await {
            Ok(output) => {
                let promoted = output.output.execution.as_ref().and_then(|evidence| {
                    matches!(
                        evidence.status,
                        ToolExecutionStatus::Running | ToolExecutionStatus::RunningAfterTimeout
                    )
                    .then(|| evidence.task_id.as_deref())
                    .flatten()
                });
                if let Some(task_id) = promoted {
                    let task = tasks.track_promoted_scoped(task_id, owner, thread_owner);
                    if client_supports_tasks {
                        return Ok(CallToolResponse::Task(CreateTaskResult::new(task)));
                    }
                }
                let output = output.into_tool_output();
                let result = if output.is_error() == Some(true) {
                    rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(
                        output.text,
                    )])
                } else {
                    rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
                        output.text,
                    )])
                };
                peri_mcp_common::result_mapping::with_execution(result, output.execution.as_ref())
            }
            Err(error) => {
                rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(
                    peri_mcp_common::result_mapping::failure_text("Bash", error.as_ref()),
                )])
            }
        };
        Ok(CallToolResponse::Complete(result))
    }
}
