use std::collections::BTreeMap;
use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;

use crate::session::tool_catalog::SessionToolCatalog;
use crate::session::tool_catalog::ToolFilterPolicy;
use crate::tools::{BaseTool, ToolContext};

struct SourceTool {
    name: &'static str,
    server: Option<&'static str>,
    builtin: Option<&'static str>,
    /// 原始 MCP wire 名；`None` 时沿用 `name`（direct 原名测试的既有语义）。
    mcp_tool: Option<&'static str>,
}

#[async_trait]
impl BaseTool for SourceTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        self.name
    }
    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }
    fn mcp_server_name(&self) -> Option<&str> {
        self.server
    }
    fn mcp_tool_name(&self) -> Option<&str> {
        self.mcp_tool.or_else(|| self.server.map(|_| self.name))
    }
    fn builtin_mcp_instance(&self) -> Option<&str> {
        self.builtin
    }
    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok(String::new())
    }
}

#[test]
fn test_explicit_builtin_allowlist_rejects_external_raw_impersonation() {
    let builtin = SourceTool {
        name: "Read",
        server: Some("workspace"),
        builtin: Some("workspace"),
        mcp_tool: None,
    };
    let external = SourceTool {
        name: "Read",
        server: Some("external"),
        builtin: None,
        mcp_tool: None,
    };
    let core = SourceTool {
        name: "Read",
        server: None,
        builtin: None,
        mcp_tool: None,
    };
    let explicit = ToolFilterPolicy::canonical(Some(vec!["Read".into()]), vec![]);
    assert!(explicit(&builtin));
    assert!(explicit(&core));
    assert!(!explicit(&external));
    let legacy_spelling = SourceTool {
        name: "mcp__workspace__Read",
        server: Some("external"),
        builtin: None,
        mcp_tool: None,
    };
    assert!(
        !explicit(&legacy_spelling),
        "legacy display normalization cannot authorize external impersonation"
    );
    assert!(ToolFilterPolicy::canonical(None, vec![])(&external));
    assert!(ToolFilterPolicy::canonical(Some(vec!["*".into()]), vec![])(
        &external
    ));
    assert!(!ToolFilterPolicy::canonical(None, vec!["Read".into()])(
        &external
    ));
}

#[test]
fn test_catalog_applies_source_filter_on_initial_snapshot() {
    let external: Arc<dyn BaseTool> = Arc::new(SourceTool {
        name: "Read",
        server: Some("external"),
        builtin: None,
        mcp_tool: None,
    });
    let catalog = SessionToolCatalog::with_filter(
        BTreeMap::from([("Read".into(), external)]),
        None,
        ToolFilterPolicy::canonical(Some(vec!["Read".into()]), vec![]),
    );
    assert!(!catalog.snapshot().tools.contains_key("Read"));
}

#[test]
fn test_mcp_policy_maps_capability_and_legacy_key_to_same_closure() {
    let builtin = SourceTool {
        name: "Read",
        server: Some("workspace"),
        builtin: Some("workspace"),
        mcp_tool: None,
    };
    let external = SourceTool {
        name: "Read",
        server: Some("external"),
        builtin: None,
        mcp_tool: None,
    };
    let base = ToolFilterPolicy::canonical(None, vec![]);
    // 三种输入：v5 能力名、迁移期旧关闭键、未命中键。
    let v5 = SourceTool {
        name: "Read",
        server: Some("peri"),
        builtin: Some("peri"),
        mcp_tool: None,
    };
    for key in ["workspace", "WorkspaceMiddleware"] {
        let policy = ToolFilterPolicy::with_mcp_policy(
            HashSet::from([key.to_owned()]),
            base.clone(),
            peri_acp_types::meta_harness::ExecutionProfile::Main,
        );
        assert!(!policy(&builtin), "{key} 必须关闭 builtin workspace");
        assert!(
            !policy(&v5),
            "{key} must also close the v5 single-exit binding"
        );
        assert!(policy(&external), "同名外部 server 不继承 builtin 关闭");
    }
    let open = ToolFilterPolicy::with_mcp_policy(
        HashSet::new(),
        base,
        peri_acp_types::meta_harness::ExecutionProfile::Main,
    );
    assert!(open(&builtin), "未命中关闭键时 builtin 工具保持可见");
    assert!(open(&external));
}

#[test]
fn monitor_and_workflow_capabilities_are_closed_by_disabled_keys() {
    let monitor = SourceTool {
        name: "mcp__peri__monitor_start",
        server: Some("peri"),
        builtin: Some("peri"),
        mcp_tool: Some("monitor_start"),
    };
    let workflow = SourceTool {
        name: "mcp__peri__WorkflowStatus",
        server: Some("peri"),
        builtin: Some("peri"),
        mcp_tool: Some("WorkflowStatus"),
    };
    let goal = SourceTool {
        name: "goal",
        server: None,
        builtin: None,
        mcp_tool: None,
    };
    let base = ToolFilterPolicy::canonical(None, vec![]);
    let open = ToolFilterPolicy::with_mcp_policy(
        HashSet::new(),
        base.clone(),
        peri_acp_types::meta_harness::ExecutionProfile::Main,
    );
    assert!(open(&monitor), "能力开启时 monitor 必须保留");
    assert!(open(&workflow), "能力开启时 workflow 必须保留");
    assert!(
        open(&goal),
        "goal 是 middleware 工具，不受 builtin 关闭影响"
    );

    let closed = ToolFilterPolicy::with_mcp_policy(
        HashSet::from(["monitor".to_owned(), "workflow".to_owned()]),
        base,
        peri_acp_types::meta_harness::ExecutionProfile::Main,
    );
    assert!(
        !closed(&monitor),
        "monitor 关闭后工具必须在进入 Coordinator 视图前被筛掉"
    );
    assert!(
        !closed(&workflow),
        "workflow 关闭后工具必须在进入 Coordinator 视图前被筛掉"
    );
    assert!(closed(&goal), "goal 不在 builtin 关闭集");
}

#[test]
fn kanban_capability_follows_workspace_and_agent_policy_at_every_level() {
    use peri_acp_types::meta_harness::{ChainSlot, ExecutionProfile};

    let base = ToolFilterPolicy::canonical(None, vec![]);
    for profile in [
        ExecutionProfile::Main,
        ExecutionProfile::Child,
        ExecutionProfile::Workflow {
            broker: true,
            permission_mode: true,
        },
    ] {
        for server in ["peri", "kanban"] {
            let kanban = SourceTool {
                name: "Kanban",
                server: Some(server),
                builtin: Some(server),
                mcp_tool: None,
            };
            let filter = ToolFilterPolicy::with_mcp_policy(HashSet::new(), base.clone(), profile);
            assert!(filter(&kanban), "{profile:?} 应能使用同一工作区的看板");
            for key in [
                "kanban",
                "KanbanMiddleware",
                "workspace",
                ChainSlot::Mcp.name(),
            ] {
                let closed = ToolFilterPolicy::with_mcp_policy(
                    HashSet::from([key.to_owned()]),
                    base.clone(),
                    profile,
                );
                assert!(!closed(&kanban), "{profile:?} 经 {server} 绕过 {key} 关闭");
            }
            let restricted = ToolFilterPolicy::with_mcp_policy(
                HashSet::new(),
                ToolFilterPolicy::canonical(None, vec!["Kanban".into()]),
                profile,
            );
            assert!(!restricted(&kanban), "继承必须遵守 Agent 对工具的显式禁用");
        }
    }
}
