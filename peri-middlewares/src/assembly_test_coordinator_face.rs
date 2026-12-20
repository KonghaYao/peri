//! Coordinator face 装配接线测试：active 注入过滤，inactive 保持完整面。

use std::sync::Arc;

use async_trait::async_trait;
use peri_agent::agent::state::AgentState;
use peri_agent::session::factory;
use peri_agent::session::factory::ChainSlot;
use peri_agent::tools::BaseTool;

use crate::assembly::{AssemblyContext, ProductionChainAssembler};

use super::base_context;

/// 装配接线测试用的最小工具桩：携带 builtin 传输身份，供授权谓词判能力。
struct StubFaceTool {
    name: &'static str,
    direct: bool,
    mcp_server: Option<&'static str>,
    mcp_tool: Option<&'static str>,
    builtin: Option<&'static str>,
}

impl StubFaceTool {
    fn direct(name: &'static str) -> Self {
        Self {
            name,
            direct: true,
            mcp_server: None,
            mcp_tool: None,
            builtin: None,
        }
    }

    fn builtin(name: &'static str, mcp_tool: &'static str) -> Self {
        Self {
            name,
            direct: false,
            mcp_server: Some("peri"),
            mcp_tool: Some(mcp_tool),
            builtin: Some("peri"),
        }
    }

    fn board() -> Self {
        Self {
            name: "mcp__board__task_create",
            direct: false,
            mcp_server: Some("board"),
            mcp_tool: Some("task_create"),
            builtin: None,
        }
    }

    fn deferred(name: &'static str) -> Self {
        Self {
            name,
            direct: false,
            mcp_server: None,
            mcp_tool: None,
            builtin: None,
        }
    }
}

#[async_trait]
impl BaseTool for StubFaceTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        self.name
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    fn is_direct(&self) -> bool {
        self.direct
    }

    fn namespace(&self) -> Option<&str> {
        matches!(self.name, "ToolSearch" | "ToolInvoke").then_some("meta")
    }

    fn mcp_server_name(&self) -> Option<&str> {
        self.mcp_server
    }

    fn mcp_tool_name(&self) -> Option<&str> {
        self.mcp_tool
    }

    fn is_managed_board(&self) -> bool {
        self.mcp_server == Some("board")
    }

    fn builtin_mcp_instance(&self) -> Option<&str> {
        self.builtin
    }

    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok(format!("invoked:{}", self.name))
    }
}

fn face_assembly_tools() -> Vec<Arc<dyn BaseTool>> {
    vec![
        Arc::new(StubFaceTool::direct("ToolSearch")),
        Arc::new(StubFaceTool::direct("ToolInvoke")),
        Arc::new(StubFaceTool::direct("Agent")),
        Arc::new(StubFaceTool::direct("Read")),
        Arc::new(StubFaceTool::board()),
        Arc::new(StubFaceTool::builtin("mcp__peri__cron_list", "cron_list")),
        Arc::new(StubFaceTool::deferred("goal")),
    ]
}

fn install_face_assembly_tools(ctx: &mut AssemblyContext) {
    let mut tools = ctx.shared_tools.write();
    for tool in face_assembly_tools() {
        tools.insert(tool.name().to_string(), tool);
    }
}

async fn search_count(tool: &Arc<dyn BaseTool>, query: &str) -> usize {
    let output = tool
        .invoke(
            serde_json::json!({"query": query}),
            peri_agent::tools::ToolContext::new(&[], "/tmp"),
        )
        .await
        .expect("ToolSearch query must execute");
    let value: serde_json::Value = serde_json::from_str(&output).expect("search JSON");
    value["results"].as_array().expect("results").len()
}

/// 装配接线：Coordinator 激活时 ToolSearch 拿到 face，索引与 direct 声明
/// 只保留允许项。若装配漏掉 `with_face`，cron 会留在索引里而失败。
#[tokio::test]
async fn coordinator_active_assembly_injects_tool_search_face() {
    let mut ctx = base_context();
    ctx.meta_harness_disabled
        .remove(ChainSlot::Coordinator.name());
    for slot in [ChainSlot::Todo, ChainSlot::SubAgent] {
        ctx.meta_harness_disabled.insert(slot.name().to_owned());
    }
    let mode = Arc::new(peri_acp_types::coordinator::CoordinatorMode::new(true));
    mode.set_active(true);
    ctx.coordinator_mode = mode;
    install_face_assembly_tools(&mut ctx);

    let out = factory::build_middleware_chain(&ProductionChainAssembler, &ctx)
        .expect("assembly with coordinator active");
    assert!(out.subagent_mw.is_none());
    assert!(!out
        .chain
        .collect_prompt_sections()
        .iter()
        .any(|s| s.id == "11_subagent"));
    out.chain
        .run_before_reason_catalog(&mut AgentState::new(ctx.cwd.clone()))
        .await
        .expect("reason catalog rebind");

    let (search, description, invoke_example) = {
        let tools = ctx.shared_tools.read();
        let search = tools
            .get("ToolSearch")
            .cloned()
            .expect("ToolSearch present");
        let description = search.description().to_string();
        let invoke_example = tools
            .get("ToolInvoke")
            .expect("ToolInvoke present")
            .parameters()["properties"]["name"]["description"]
            .as_str()
            .expect("ToolInvoke name description")
            .to_string();
        (search, description, invoke_example)
    };

    assert_eq!(
        search_count(&search, "select:mcp__board__task_create").await,
        1
    );
    assert_eq!(search_count(&search, "select:goal").await, 1);
    assert_eq!(
        search_count(&search, "select:mcp__peri__cron_list").await,
        0,
        "装配漏接 face 时 cron 会留在索引"
    );
    assert!(
        !description.contains("Read"),
        "direct 声明不得泄漏 Read: {description}"
    );
    assert!(
        description.contains("deferred capabilities managed by the session"),
        "Coordinator 开启时 ToolSearch 使用中性文案: {description}"
    );
    assert!(!description.contains("cron"));
    assert!(invoke_example.contains("the name returned by ToolSearch"));
    assert!(!invoke_example.contains("cron"));
}

/// 装配接线：Coordinator 不激活时 face 是 no-op，普通会话保持完整索引。
#[tokio::test]
async fn coordinator_inactive_assembly_leaves_tool_search_face_open() {
    let mut ctx = base_context();
    ctx.meta_harness_disabled
        .remove(ChainSlot::Coordinator.name());
    ctx.coordinator_mode = Arc::new(peri_acp_types::coordinator::CoordinatorMode::new(false));
    install_face_assembly_tools(&mut ctx);

    let out = factory::build_middleware_chain(&ProductionChainAssembler, &ctx)
        .expect("assembly with coordinator inactive");
    out.chain
        .run_before_reason_catalog(&mut AgentState::new(ctx.cwd.clone()))
        .await
        .expect("reason catalog rebind");

    let (search, description, has_read, invoke_example) = {
        let tools = ctx.shared_tools.read();
        let search = tools
            .get("ToolSearch")
            .cloned()
            .expect("ToolSearch present");
        let description = search.description().to_string();
        let has_read = tools.contains_key("Read");
        let invoke_example = tools
            .get("ToolInvoke")
            .expect("ToolInvoke present")
            .parameters()["properties"]["name"]["description"]
            .as_str()
            .expect("ToolInvoke name description")
            .to_string();
        (search, description, has_read, invoke_example)
    };

    assert_eq!(
        search_count(&search, "select:mcp__peri__cron_list").await,
        1
    );
    assert_eq!(
        search_count(&search, "select:mcp__board__task_create").await,
        1
    );
    assert!(
        description.contains("Read"),
        "普通会话 direct 声明必须保留 Read: {description}"
    );
    assert!(
        description.contains("capabilities like MCP tools, cron scheduling, etc."),
        "普通会话 ToolSearch 必须保持 main 文案: {description}"
    );
    assert!(description.contains("select:mcp__peri__cron_list,mcp__peri__cron_remove"));
    assert!(invoke_example.contains("mcp__peri__cron_list"));
    assert!(has_read, "普通会话工具面不得被 Coordinator 裁剪");
}

#[test]
fn standalone_agent_schema_has_no_board_control_fields() {
    for closed in [
        None,
        Some("board"),
        Some("workspace"),
        Some(ChainSlot::Mcp.name()),
        Some(ChainSlot::Coordinator.name()),
    ] {
        let mut ctx = base_context();
        ctx.meta_harness_disabled.clear();
        if let Some(key) = closed {
            ctx.meta_harness_disabled.insert(key.to_owned());
        }
        let out = factory::build_middleware_chain(&ProductionChainAssembler, &ctx).unwrap();
        let agent = out
            .chain
            .collect_tools(&ctx.cwd)
            .into_iter()
            .find(|tool| tool.name() == "Agent")
            .unwrap();
        let schema = agent.parameters();
        let properties = schema["properties"].as_object().unwrap();
        for key in [
            "board",
            "brief_file",
            "goal_id",
            "task_id",
            "item_id",
            "role",
        ] {
            assert!(!properties.contains_key(key));
        }
    }
}
