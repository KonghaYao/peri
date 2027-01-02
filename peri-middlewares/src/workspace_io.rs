use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rmcp::model::CancelledNotificationParam;
use rmcp::model::ClientRequest;
use rmcp::model::CustomRequest;
use rmcp::model::RequestId;
use rmcp::model::ServerResult;
use rmcp::service::Peer;
use rmcp::service::PeerRequestOptions;
use rmcp::service::RoleClient;

use crate::mcp::{ClientStatus, McpClientPool};

#[async_trait]
pub trait WorkspaceFileReader: Send + Sync {
    async fn read_text(&self, path: &Path) -> Result<String, WorkspaceReadError>;

    async fn read_mention(
        &self,
        path: &str,
        line_start: Option<usize>,
        line_end: Option<usize>,
    ) -> Result<WorkspaceMentionContent, WorkspaceReadError> {
        let _ = (path, line_start, line_end);
        Err(WorkspaceReadError::Unavailable)
    }

    async fn current_branch(&self) -> Result<Option<String>, WorkspaceReadError> {
        Err(WorkspaceReadError::Unavailable)
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMentionContent {
    pub path: String,
    pub content: String,
    pub line_start: Option<usize>,
    pub line_end: Option<usize>,
    pub truncated: bool,
    pub is_dir: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WorkspaceReadError {
    #[error("workspace reader unavailable")]
    Unavailable,
    #[error("workspace path is not UTF-8")]
    InvalidPath,
    #[error("workspace read timed out")]
    Timeout,
    #[error("workspace file not found")]
    NotFound,
    #[error("workspace read failed")]
    ReadFailed,
    #[error("invalid workspace read response")]
    InvalidResponse,
}

pub(crate) struct McpWorkspaceFileReader {
    pool: Option<Arc<McpClientPool>>,
    session_id: Option<String>,
}

struct PendingWorkspaceRequest {
    peer: Peer<RoleClient>,
    id: Option<RequestId>,
}

impl Drop for PendingWorkspaceRequest {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let peer = self.peer.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = peri_time::timeout(
                        Duration::from_secs(1),
                        peer.notify_cancelled(CancelledNotificationParam::new(
                            Some(id),
                            Some("workspace request cancelled".into()),
                        )),
                    )
                    .await;
                });
            }
        }
    }
}

impl McpWorkspaceFileReader {
    pub(crate) fn new(
        pool: Option<Arc<McpClientPool>>,
        session_id: Option<String>,
        disabled: &std::collections::HashSet<String>,
    ) -> Self {
        let closed = crate::mcp::builtin::closed_instances(disabled);
        Self {
            pool: pool.filter(|pool| {
                let source = pool.capability_source("workspace");
                !crate::mcp::builtin::is_capability_closed("workspace", source.as_ref(), &closed)
            }),
            session_id,
        }
    }
    async fn request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, WorkspaceReadError> {
        let pool = self
            .pool
            .as_ref()
            .filter(|pool| !workspace_closed(pool))
            .ok_or(WorkspaceReadError::Unavailable)?;
        let handle = pool
            .capability_client_visible_to("workspace", self.session_id.as_deref())
            .filter(|handle| matches!(handle.status, ClientStatus::Connected))
            .filter(|handle| crate::mcp::builtin::is_workspace_source(handle.source.as_ref()))
            .ok_or(WorkspaceReadError::Unavailable)?;
        let peer = handle
            .peer
            .as_ref()
            .ok_or(WorkspaceReadError::Unavailable)?;
        let generation = pool.handle_generation(&handle);
        let owner = pool.acp_owners.read().get("workspace").cloned();
        let request = CustomRequest::new(method, params);
        let deadline = peri_time::monotonic_now() + Duration::from_secs(10);
        let request = peri_time::timeout_at(
            deadline,
            peer.send_request_with_option(
                ClientRequest::CustomRequest(request),
                PeerRequestOptions::no_options(),
            ),
        )
        .await
        .map_err(|_| WorkspaceReadError::Timeout)?
        .map_err(|_| WorkspaceReadError::ReadFailed)?;
        let mut pending = PendingWorkspaceRequest {
            peer: peer.clone(),
            id: Some(request.id.clone()),
        };
        let result = peri_time::timeout_at(deadline, request.await_response())
            .await
            .map_err(|_| WorkspaceReadError::Timeout)?
            .map_err(|_| WorkspaceReadError::ReadFailed)?;
        pending.id.take();
        if workspace_closed(pool)
            || pool.acp_owners.read().get("workspace").cloned() != owner
            || !pool
                .capability_client_visible_to("workspace", self.session_id.as_deref())
                .is_some_and(|current| {
                    Arc::ptr_eq(&current, &handle)
                        && matches!(current.status, ClientStatus::Connected)
                        && pool.handle_generation(&current) == generation
                })
        {
            return Err(WorkspaceReadError::Unavailable);
        }
        match result {
            ServerResult::CustomResult(result) => Ok(result.0),
            _ => Err(WorkspaceReadError::InvalidResponse),
        }
    }
}

#[async_trait]
impl WorkspaceFileReader for McpWorkspaceFileReader {
    async fn read_text(&self, path: &Path) -> Result<String, WorkspaceReadError> {
        let path = path.to_str().ok_or(WorkspaceReadError::InvalidPath)?;
        let response = self
            .request(
                "workspace/readText",
                Some(serde_json::json!({"path": path})),
            )
            .await?;
        match response.get("text") {
            Some(serde_json::Value::String(text)) => Ok(text.clone()),
            Some(serde_json::Value::Null) => Err(WorkspaceReadError::NotFound),
            _ => Err(WorkspaceReadError::InvalidResponse),
        }
    }

    async fn read_mention(
        &self,
        path: &str,
        line_start: Option<usize>,
        line_end: Option<usize>,
    ) -> Result<WorkspaceMentionContent, WorkspaceReadError> {
        let mut params = serde_json::json!({ "path": path });
        if let Some(line_start) = line_start {
            params["lineStart"] = serde_json::json!(line_start);
        }
        if let Some(line_end) = line_end {
            params["lineEnd"] = serde_json::json!(line_end);
        }
        let response = self.request("workspace/readMention", Some(params)).await?;
        let content: WorkspaceMentionContent =
            serde_json::from_value(response).map_err(|_| WorkspaceReadError::InvalidResponse)?;
        if content.path != path || content.line_start != line_start || content.line_end != line_end
        {
            return Err(WorkspaceReadError::InvalidResponse);
        }
        Ok(content)
    }

    async fn current_branch(&self) -> Result<Option<String>, WorkspaceReadError> {
        // S9a3a：cold 远端 workspace 的 `workspace/gitBranch` 是自定义 MCP 请求，
        // 与 tools/call 一样会启动真实后端。git 归因的分支观察属于可选探测，
        // 首个真实调用之前按不可得处理（调用方忽略该错误）；启动后下一轮恢复。
        if self
            .pool
            .as_ref()
            .is_some_and(|pool| pool.remote_workspace_deferred())
        {
            return Err(WorkspaceReadError::Unavailable);
        }
        let result = self.request("workspace/gitBranch", None).await?;
        match result.get("branch") {
            Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(branch)) => Ok(Some(branch.clone())),
            _ => Err(WorkspaceReadError::InvalidResponse),
        }
    }
}

fn workspace_closed(pool: &McpClientPool) -> bool {
    !pool.is_open()
        || pool.builtin_instance_context().is_some_and(|context| {
            let source = pool.capability_source("workspace");
            crate::mcp::builtin::is_capability_closed("workspace", source.as_ref(), &context.closed)
        })
}

#[cfg(test)]
#[path = "workspace_io_test.rs"]
mod tests;
