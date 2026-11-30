//! `tools/call` 返回 `CreateTaskResult` 时的宿主侧登记。
//!
//! 远端已开始的后台工作必须先在宿主任务目录登记（回执/任务面板/终态投递），
//! 再交给任务观察循环。本分支从 [`super::McpToolBridge::invoke_output`] 抽出，
//! 让工具桥接文件保持在规模标准内；语义（owner、shell 判定、监控身份、回执
//! 文案）逐字保留。

use std::sync::Arc;

use peri_acp_types::tasks::BgTaskKind;
use peri_acp_types::tasks::ExternalExecutionGuard;
use peri_acp_types::tasks::TaskTerminalDelivery;
use peri_agent::tools::ToolOutput;
use rmcp::model::CreateTaskResult;
use rmcp::service::Peer;
use rmcp::service::RoleClient;

use crate::mcp::client::task_owner_metadata;
use crate::mcp::client::InteractionRoute;
use crate::mcp::client::McpClientPool;
use crate::mcp::client::TaskInteraction;
use crate::mcp::tool_bridge::McpToolBridge;
use crate::mcp::tool_bridge::ToolCallError;
use crate::mcp::tool_execution;

/// 一次后台任务启动所需的借用面。
pub(super) struct TaskStart<'a> {
    pub(super) bridge: &'a McpToolBridge,
    pub(super) pool: &'a Arc<McpClientPool>,
    pub(super) session_id: &'a str,
    pub(super) input: &'a serde_json::Value,
    pub(super) delivery: Option<Arc<dyn TaskTerminalDelivery>>,
    /// 已确认远端调用成功；登记成功后停止执行守护。
    pub(super) execution_guard: Box<dyn ExternalExecutionGuard>,
    pub(super) peer: &'a Peer<RoleClient>,
    /// 本次调用的交互归属；`input_required` 必须沿它复用既有 elicitation 面。
    pub(super) interaction: Option<&'a InteractionRoute>,
    pub(super) created: CreateTaskResult,
}

type TaskStartResult = Result<ToolOutput, Box<dyn std::error::Error + Send + Sync>>;

pub(super) fn start(task: TaskStart<'_>) -> TaskStartResult {
    let TaskStart {
        bridge,
        pool,
        session_id,
        input,
        delivery,
        mut execution_guard,
        peer,
        interaction,
        created,
    } = task;
    let task_created_at = created.task.created_at;
    let task_id = created.task.task_id;
    let capability_source =
        task_owner_metadata::tool_capability(bridge.client.source.as_ref(), &bridge.tool_name);
    let owner_scoped = capability_source
        .is_some_and(|capability| capability.host_injection.task_owner_scoped)
        || (capability_source.is_none()
            && task_owner_metadata::source_uses_task_owner(bridge.client.source.as_ref()));
    let is_shell = bridge.tool_name == "Bash"
        && (capability_source.is_some_and(|capability| capability.name == "workspace")
            || matches!(
                bridge.client.source.as_ref(),
                Some(crate::mcp::config::ConfigSource::Builtin { instance })
                    if instance == "workspace"
            )
            || matches!(
                bridge.client.source.as_ref(),
                Some(crate::mcp::config::ConfigSource::WorkspaceRemote)
            ));
    // 任务面板与终态语义按能力身份（workspace/monitor）而不是出口名。
    let task_server = capability_source
        .map(|capability| capability.legacy_instance.to_string())
        .unwrap_or_else(|| bridge.server_name.clone());
    let summary = if is_shell {
        input
            .get("command")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Bash")
    } else {
        bridge.tool_name.as_str()
    };
    let kind = if is_shell {
        BgTaskKind::Shell
    } else {
        BgTaskKind::Mcp
    };
    let (manager, registration) = pool.external_task_registration(
        session_id,
        Some(session_id),
        delivery.clone(),
        &task_server,
        &task_id,
        kind,
        summary,
        owner_scoped,
        &task_created_at,
    )?;
    let ticket = match manager.register_external(registration) {
        Ok(ticket) => {
            execution_guard.confirm_stopped();
            ticket
        }
        Err(reason) => {
            return Err(Box::new(ToolCallError::CallFailed {
                server: bridge.server_name.clone(),
                tool: bridge.tool_name.clone(),
                reason: format!(
                    "{reason}; remote task {task_id} started but local registration failed; \
                     do not repeat the invocation"
                ),
            }));
        }
    };
    let public_id = ticket.task_id().to_owned();
    let task_ref =
        peri_acp_types::interaction::TaskInteractionRef::new(session_id, task_id.clone());
    if let Err(error) =
        pool.spawn_managed_task_subscription(crate::mcp::client::ManagedTaskSubscription {
            server: task_server,
            session_id: session_id.to_owned(),
            raw_task_id: task_id.clone(),
            ticket,
            owner_scoped,
            is_workspace_shell: is_shell,
            initial_peer: peer.clone(),
            interaction: interaction.map(|route| TaskInteraction::from_route(route, task_ref)),
        })
    {
        if error != crate::mcp::task_scope::TaskAdmissionError::DuplicateKey {
            return Err(Box::new(ToolCallError::CallFailed {
                server: bridge.server_name.clone(),
                tool: bridge.tool_name.clone(),
                reason: format!(
                    "background task {public_id} exists, but its monitor was not admitted: {error}; \
                     completion delivery is not guaranteed; do not repeat the command"
                ),
            }));
        }
    }
    // Monitor reminders are driven by the task subscription's `tasks/get`
    // polling: alert hits wake while the task runs, and the terminal state
    // always wakes the initiator once (with any unreported hits merged into
    // it). The receipt below must still not promise resumable delivery.
    // v5 单出口按能力身份判定；迁移期仍按实例名。
    let is_monitor = capability_source.is_some_and(|capability| capability.name == "monitor")
        || (capability_source.is_none()
            && matches!(
                bridge.client.source.as_ref(),
                Some(crate::mcp::config::ConfigSource::Builtin { instance }) if instance == "monitor"
            ));
    if is_monitor {
        // The model sees the receipt, not the raw `CreateTaskResult`.
        // Expose both ids: `public_id` is the host task id (host task
        // management and the Tasks panel only), while the server task id
        // is what `monitor_read`/`monitor_stop`/`monitor_list` and MCP
        // `tasks/get` accept.
        return Ok(tool_execution::monitor_started(public_id, &task_id));
    }
    // 回执只承诺可达的投递：有 canonical 路由 = 结果到达时持久记录；
    // 否则只声称活跃期送达。结果尚未产生，不得提前声称已写入 transcript，
    // 也不承诺进程重启后恢复后台执行。
    let delivery_note = if delivery.is_some() {
        "Its completion result will be delivered to the initiating session when it \
         arrives; the delivered result is recorded at that point."
    } else {
        "Its completion result will be delivered to the initiating session \
         while that session is live."
    };
    Ok(tool_execution::task_started(public_id, delivery_note))
}
