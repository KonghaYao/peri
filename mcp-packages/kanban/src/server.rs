//! `kanban` 能力包的 MCP 面：direct `Kanban` 工具 + `kanban://` 只读资源。
//!
//! 生产路径经 v5 单出口 `peri` 的 router 装配；能力关闭、`workspace` 依赖与
//! 子 Agent/Workflow 继承限制由宿主策略执行。快照一次返回完整 goal/task/item 树，
//! 避免按 goal 逐个读取。

use std::fmt::{self, Debug, Formatter};
use std::path::PathBuf;
use std::sync::Arc;

use peri_agent::tools::{BaseTool, ToolContext};
use peri_mcp_common::invocation::initiator_session_id_from_meta;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ResourceTemplate,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::ErrorData as McpError;
use rmcp::ServerHandler;

use crate::snapshot;
use crate::store::KanbanStore;
use crate::tool::KanbanTool;
use crate::types::KanbanError;

/// 完整看板快照资源。
pub const KANBAN_SNAPSHOT_URI: &str = "kanban://snapshot";
/// 单 goal 资源模板。
pub const KANBAN_GOAL_URI_TEMPLATE: &str = "kanban://goals/{goalId}";
const KANBAN_GOAL_URI_PREFIX: &str = "kanban://goals/";
/// `Implementation::name`，与注册表实例名 `"kanban"` 是两件事。
const KANBAN_SERVER_NAME: &str = "peri-kanban-mcp";

/// `kanban` 实例的 handler：持有同一个 store 的工具与资源面。
pub struct KanbanMcpServer {
    tools: Vec<Arc<dyn BaseTool>>,
    store: Arc<KanbanStore>,
}

impl Debug for KanbanMcpServer {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KanbanMcpServer")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl KanbanMcpServer {
    /// 生产构造：工具与资源共享同一 workspace store 与进程级 operation lock。
    #[must_use]
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let store = Arc::new(KanbanStore::new(workspace_root));
        let tools: Vec<Arc<dyn BaseTool>> =
            vec![Arc::new(KanbanTool::from_store(Arc::clone(&store)))];
        Self { tools, store }
    }
}

impl ServerHandler for KanbanMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            KANBAN_SERVER_NAME,
            env!("CARGO_PKG_VERSION"),
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(peri_mcp_common::list_tools_of(&self.tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        // 通用 MCP 调用面没有 ToolContext.session_id；归属只能从宿主注入的
        // `_meta["peri.invocation"].initiatorSessionId` 还原（rmcp 把它放在
        // RequestContext.meta）。缺失时保持 None（create_goal 的
        // owner_session 留空），不 panic。
        let mut tool_context = ToolContext::new(&[], "");
        tool_context.session_id = initiator_session_id_from_meta(&context.meta);
        // RMCP 取消只触发令牌，丢弃调用 future 才能通知等待写锁的阻塞线程。
        tokio::select! {
            biased;
            _ = context.ct.cancelled() => Err(McpError::internal_error("kanban request cancelled", None)),
            result = peri_mcp_common::invoke_tool_call_with_context(&self.tools, tool_context, &request) => result,
        }
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(vec![Resource::new(
            KANBAN_SNAPSHOT_URI,
            "Workspace kanban snapshot",
        )
        .with_mime_type("application/json")]))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new(KANBAN_GOAL_URI_TEMPLATE, "Kanban goal")
                .with_mime_type("application/json"),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri.clone();
        let resource = KanbanResource::parse(&uri).ok_or_else(|| {
            McpError::resource_not_found(format!("unknown kanban resource: {uri}"), None)
        })?;
        let store = Arc::clone(&self.store);
        // 看板读写是同步 std::fs；与工具一样移出 async worker。
        let read = tokio::task::spawn_blocking(move || read_resource_body(&store, resource))
            .await
            .map_err(|error| {
                McpError::internal_error(format!("kanban resource worker failed: {error}"), None)
            })?;
        let payload = read.unwrap_or_else(|error| snapshot::error_envelope(&error));
        let text = serde_json::to_string(&payload).map_err(|error| {
            McpError::internal_error(format!("encode kanban resource: {error}"), None)
        })?;
        Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
            vec![ResourceContents::text(text, request.uri).with_mime_type("application/json")],
        )))
    }
}

/// `kanban://` 资源选择；未知 URI 在进入 store 前拒绝。
enum KanbanResource {
    Snapshot,
    Goal(String),
}

impl KanbanResource {
    fn parse(uri: &str) -> Option<Self> {
        if uri == KANBAN_SNAPSHOT_URI {
            return Some(Self::Snapshot);
        }
        let goal_id = uri.strip_prefix(KANBAN_GOAL_URI_PREFIX)?;
        // goal id 形状不允许路径分隔符；空段不是合法模板参数。
        (!goal_id.is_empty() && !goal_id.contains('/')).then(|| Self::Goal(goal_id.to_owned()))
    }
}

fn read_resource_body(
    store: &KanbanStore,
    resource: KanbanResource,
) -> Result<serde_json::Value, KanbanError> {
    match resource {
        KanbanResource::Snapshot => {
            let goals = store.load_all_goals()?;
            Ok(snapshot::success_envelope(&goals))
        }
        KanbanResource::Goal(goal_id) => {
            let goal = store.load_goal(&goal_id)?;
            Ok(snapshot::success_envelope(&[goal]))
        }
    }
}
