//! The Workspace instance serves all sessions in its pool. Board children use
//! the same file implementations with canonical-root enforcement, while Bash
//! stays on the normal owner-scoped shell path. No child argument can select
//! the unrestricted file table.

use super::{
    Arc, BaseTool, EditFileTool, FolderOperationsTool, GlobFilesTool, GrepTool, ReadFileTool,
    WorkspaceMcpServer, WriteFileTool,
};
use peri_acp_types::builtin_mcp::BoardChildren;
use rmcp::model::RequestMetaObject;

pub(super) fn file_tools(cwd: &str, confined: bool) -> Vec<Arc<dyn BaseTool>> {
    vec![
        Arc::new(ReadFileTool::with_policy(cwd, confined)),
        Arc::new(WriteFileTool::with_policy(cwd, confined)),
        Arc::new(EditFileTool::with_policy(cwd, confined)),
        Arc::new(GlobFilesTool::with_policy(cwd, confined)),
        Arc::new(GrepTool::with_policy(cwd, confined)),
    ]
}

#[derive(Clone)]
pub(super) struct BoardTools {
    registry: BoardChildren,
    tools: Vec<Arc<dyn BaseTool>>,
}

impl WorkspaceMcpServer {
    /// Use the host's child registration, never a model-supplied argument.
    #[must_use]
    pub fn with_confined_agents(mut self, registry: BoardChildren) -> Self {
        let mut tools = file_tools(&self.cwd, true);
        tools.push(Arc::new(FolderOperationsTool::with_policy(
            self.cwd.as_str(),
            true,
        )));
        self.board = Some(BoardTools { registry, tools });
        self
    }

    pub(super) fn board_tools(&self, meta: &RequestMetaObject) -> Option<&[Arc<dyn BaseTool>]> {
        let board = self.board.as_ref()?;
        let session = peri_mcp_common::invocation::initiator_session_id_from_meta(meta)?;
        board.registry.contains(&session).then_some(&board.tools)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peri_mcp_common::invocation::INVOCATION_META_KEY;
    use rmcp::model::{CallToolRequestParams, CallToolResponse};
    use serde_json::json;

    #[tokio::test]
    async fn only_registered_board_children_use_the_confined_tools() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("checkout");
        std::fs::create_dir(&root).unwrap();
        let outside = temp.path().join("private.txt");
        std::fs::write(&outside, "private").unwrap();
        std::fs::write(root.join("public.txt"), "public").unwrap();
        let registry = BoardChildren::default();
        let server = WorkspaceMcpServer::standalone(root.to_str().unwrap())
            .with_confined_agents(registry.clone());
        let child = uuid::Uuid::new_v4().to_string();
        let mut meta = RequestMetaObject::default();
        meta.0 .0.insert(
            INVOCATION_META_KEY.into(),
            json!({"initiatorSessionId": child}),
        );
        assert!(server.board_tools(&meta).is_none());
        registry.register(&child).unwrap();
        let tools = server.board_tools(&meta).unwrap();
        assert_eq!(
            tools.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
            vec!["Read", "Write", "Edit", "Glob", "Grep", "folder_operations"]
        );
        for (name, args, rejected) in [
            ("Read", json!({"file_path": outside}), true),
            (
                "Write",
                json!({"file_path": outside, "content": "tamper"}),
                true,
            ),
            ("Grep", json!({"path": "..", "pattern": "private"}), true),
            (
                "folder_operations",
                json!({"operation": "list", "folder_path": outside}),
                true,
            ),
            ("Read", json!({"file_path": "public.txt"}), false),
            (
                "folder_operations",
                json!({"operation": "list", "folder_path": "."}),
                false,
            ),
        ] {
            let request =
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
            let result = peri_mcp_common::invoke_tool_call(tools, &server.cwd, &request)
                .await
                .unwrap();
            let CallToolResponse::Complete(result) = result else {
                panic!("file tools return synchronously")
            };
            assert_eq!(result.is_error.unwrap_or_default(), rejected, "{name}");
        }
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "private");
    }
}
