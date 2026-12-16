//! CoordinatorMiddleware 工具白名单、Agent 原样保留与 ToolSearch 抑制门测试。

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::RwLock;
use peri_agent::agent::stages::SharedToolMap;
use peri_agent::middleware::capabilities::CatalogState;
use peri_agent::middleware::Middleware;
use peri_agent::tools::{BaseTool, ContextRetention, ToolContext};

use super::{coordinator_tool_allowed, CoordinatorMiddleware, COORDINATOR_TOOL_NAMES};
use crate::tool_search::{ToolSearchIndex, ToolSearchMiddleware};
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::skills::{SkillToolAccess, DISCOVER_SKILLS_TOOL_NAME, SKILL_TOOL_NAME};

struct StubTool {
    name: &'static str,
    description: &'static str,
    direct: bool,
    namespace: Option<&'static str>,
    retention: ContextRetention,
    model_visible: bool,
    mcp_server: Option<&'static str>,
    mcp_tool: Option<&'static str>,
    builtin_instance: Option<&'static str>,
}

impl StubTool {
    fn new(
        name: &'static str,
        description: &'static str,
        direct: bool,
        namespace: Option<&'static str>,
    ) -> Self {
        Self {
            name,
            description,
            direct,
            namespace,
            retention: ContextRetention::Preserve,
            model_visible: true,
            mcp_server: None,
            mcp_tool: None,
            builtin_instance: None,
        }
    }

    /// 按真实 builtin 工具身份构造 deferred 工具：server/tool/builtin 三者
    /// 必须同时存在，才能证明谓词认的是传输身份而不是名字字面量。
    fn builtin_mcp(name: &'static str, description: &'static str, mcp_tool: &'static str) -> Self {
        let mut tool = Self::new(name, description, false, None);
        tool.mcp_server = Some("peri");
        tool.mcp_tool = Some(mcp_tool);
        tool.builtin_instance = Some("peri");
        tool
    }

    fn with_model_invisible(mut self) -> Self {
        self.model_visible = false;
        self
    }

    fn with_mcp_source(mut self, server: &'static str, mcp_tool: &'static str) -> Self {
        self.mcp_server = Some(server);
        self.mcp_tool = Some(mcp_tool);
        self
    }
}

#[async_trait]
impl BaseTool for StubTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        self.description
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {"prompt": {"type": "string"}},
            "required": []
        })
    }

    fn is_direct(&self) -> bool {
        self.direct
    }

    fn context_retention(&self) -> ContextRetention {
        self.retention
    }

    fn namespace(&self) -> Option<&str> {
        self.namespace
    }

    fn visible_to_model(&self) -> bool {
        self.model_visible
    }

    fn mcp_server_name(&self) -> Option<&str> {
        self.mcp_server
    }

    fn mcp_tool_name(&self) -> Option<&str> {
        self.mcp_tool
    }

    fn builtin_mcp_instance(&self) -> Option<&str> {
        self.builtin_instance
    }

    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok(format!("invoked:{}", self.name))
    }
}

struct Catalog {
    tools: SharedToolMap,
}

impl CatalogState for Catalog {
    fn local_tools(&self) -> Option<&SharedToolMap> {
        Some(&self.tools)
    }

    fn push_recall(&mut self, _item: String) {}
}

fn map(entries: Vec<Arc<dyn BaseTool>>) -> SharedToolMap {
    Arc::new(RwLock::new(
        entries
            .into_iter()
            .map(|tool| (tool.name().to_string(), tool))
            .collect::<BTreeMap<_, _>>(),
    ))
}

fn base_tools() -> Vec<Arc<dyn BaseTool>> {
    vec![
        Arc::new(StubTool::new("Kanban", "workspace board", true, None)),
        Arc::new(StubTool::new(
            "Agent",
            "dispatch subagent",
            true,
            Some("interaction"),
        )),
        Arc::new(StubTool::new(
            "AskUserQuestion",
            "ask the user",
            true,
            Some("interaction"),
        )),
        Arc::new(StubTool::new(
            SKILL_TOOL_NAME,
            "load a skill",
            true,
            Some("skills"),
        )),
        Arc::new(StubTool::new(
            DISCOVER_SKILLS_TOOL_NAME,
            "discover skills",
            true,
            Some("skills"),
        )),
        Arc::new(StubTool::new(
            "ToolSearch",
            "meta search",
            true,
            Some("meta"),
        )),
        Arc::new(StubTool::new(
            "ToolInvoke",
            "meta invoke",
            true,
            Some("meta"),
        )),
        Arc::new(StubTool::new("Read", "read file", true, None)),
        Arc::new(StubTool::new("Write", "write file", true, None)),
        Arc::new(StubTool::new("Edit", "edit file", true, None)),
        Arc::new(StubTool::new("Glob", "glob files", true, None)),
        Arc::new(StubTool::new("Grep", "grep files", true, None)),
        Arc::new(StubTool::new(
            "folder_operations",
            "list folders",
            true,
            None,
        )),
        Arc::new(StubTool::new("Bash", "run command", true, None)),
        Arc::new(StubTool::new("TodoWrite", "flat todo", true, None)),
        // 生产形态为 deferred：拒绝必须走谓词的 deferred 分支。
        Arc::new(StubTool::new("DiscoverMCP", "discover MCP", false, None)),
        Arc::new(StubTool::new(
            "mcp_read_resource",
            "read MCP resource",
            false,
            None,
        )),
        Arc::new(StubTool::new("AgentResult", "subagent result", false, None)),
    ]
}

fn names(catalog: &Catalog) -> Vec<String> {
    catalog.tools.read().keys().cloned().collect()
}

/// Coordinator 下允许的 deferred 注册名；大小写按 v5 声明表原样。
const ALLOWED_DEFERRED_NAMES: &[&str] = &[
    "mcp__peri__monitor_start",
    "mcp__peri__monitor_read",
    "mcp__peri__monitor_stop",
    "mcp__peri__monitor_list",
    "mcp__peri__Workflow",
    "mcp__peri__WorkflowStatus",
    "mcp__peri__WorkflowKill",
    "goal",
];

fn allowed_deferred_tools() -> Vec<Arc<dyn BaseTool>> {
    vec![
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__monitor_start",
            "start monitor",
            "monitor_start",
        )),
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__monitor_read",
            "read monitor output",
            "monitor_read",
        )),
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__monitor_stop",
            "stop monitor",
            "monitor_stop",
        )),
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__monitor_list",
            "list monitors",
            "monitor_list",
        )),
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__Workflow",
            "start workflow",
            "Workflow",
        )),
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__WorkflowStatus",
            "workflow status",
            "WorkflowStatus",
        )),
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__WorkflowKill",
            "kill workflow",
            "WorkflowKill",
        )),
        Arc::new(StubTool::new("goal", "session goal", false, None)),
    ]
}

#[test]
fn inactive_mode_has_no_side_effects() {
    let mode = Arc::new(CoordinatorMode::new(true));
    let middleware = CoordinatorMiddleware::new(Arc::clone(&mode));
    let mut catalog = Catalog {
        tools: map(base_tools()),
    };
    let agent_before = Arc::clone(catalog.tools.read().get("Agent").unwrap());

    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();

    assert_eq!(names(&catalog).len(), 18, "未激活时不得过滤工具");
    let agent_after = catalog.tools.read().get("Agent").cloned().unwrap();
    assert!(
        Arc::ptr_eq(&agent_before, &agent_after),
        "未激活时不得替换工具实例"
    );
    assert_eq!(agent_after.description(), "dispatch subagent");
    // 普通模式保留 skill 工具：白名单变更不得变成默认裁剪。
    assert!(catalog.tools.read().contains_key(SKILL_TOOL_NAME));
    assert!(catalog.tools.read().contains_key(DISCOVER_SKILLS_TOOL_NAME));
    assert!(middleware.prompt_contribution().is_none());
}

#[test]
fn active_mode_keeps_whitelist_and_original_agent() {
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let middleware = CoordinatorMiddleware::new(mode);
    let mut catalog = Catalog {
        tools: map(base_tools()),
    };
    let agent_before = Arc::clone(catalog.tools.read().get("Agent").unwrap());
    let agent_parameters = agent_before.parameters();
    let skill_before = Arc::clone(catalog.tools.read().get(SKILL_TOOL_NAME).unwrap());

    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();

    let mut actual = names(&catalog);
    actual.sort();
    // 目录里没有归档恢复工具时，白名单不会凭空创建它。
    assert_eq!(
        actual,
        vec![
            "Agent".to_string(),
            "AskUserQuestion".to_string(),
            "DiscoverSkillsTool".to_string(),
            "Kanban".to_string(),
            "SkillTool".to_string(),
            "ToolInvoke".to_string(),
            "ToolSearch".to_string()
        ],
        "激活后只保留目录中存在的白名单工具"
    );
    for execution_tool in [
        "Read",
        "Write",
        "Edit",
        "Glob",
        "Grep",
        "folder_operations",
        "Bash",
        "TodoWrite",
        "DiscoverMCP",
        "mcp_read_resource",
        "AgentResult",
    ] {
        assert!(
            !catalog.tools.read().contains_key(execution_tool),
            "{execution_tool} 必须被裁剪"
        );
    }
    // skill 工具仍是 direct 工具，模型可见也可调用；skill 只提供指令。
    assert_eq!(
        SkillToolAccess::from_tools(catalog.tools.read().values().map(|tool| tool.as_ref())),
        SkillToolAccess::Full,
        "coordinator 模式下 SkillTool/DiscoverSkillsTool 必须保持模型可见且可调用"
    );
    let skill_after = catalog.tools.read().get(SKILL_TOOL_NAME).cloned().unwrap();
    assert!(
        Arc::ptr_eq(&skill_before, &skill_after),
        "skill 工具只按名保留，不得被包装或替换"
    );
    assert!(skill_after.is_direct());
    let output = futures::executor::block_on(
        skill_after.invoke(serde_json::json!({}), ToolContext::new(&[], "/tmp")),
    )
    .unwrap();
    assert_eq!(output, "invoked:SkillTool");

    let agent_after = catalog.tools.read().get("Agent").cloned().unwrap();
    assert!(Arc::ptr_eq(&agent_before, &agent_after));
    assert_eq!(agent_after.name(), "Agent");
    assert_eq!(
        agent_after.parameters(),
        agent_parameters,
        "schema 不得改变"
    );
    assert!(agent_after.is_direct());
    assert_eq!(agent_after.context_retention(), ContextRetention::Preserve);
    assert_eq!(agent_after.description(), "dispatch subagent");

    let output = futures::executor::block_on(
        agent_after.invoke(serde_json::json!({}), ToolContext::new(&[], "/tmp")),
    )
    .unwrap();
    assert_eq!(output, "invoked:Agent", "保留原有调用行为");

    let contribution = middleware
        .prompt_contribution()
        .expect("激活时应注入模式说明");
    assert!(contribution.contains("Coordinator Mode"));
    assert!(contribution.contains("share the same Kanban"));
    assert!(contribution.contains("without copying"));
    assert!(contribution.contains("worker dispatch"));
    assert!(contribution.contains("expected_attempts"));
    assert!(contribution.contains("verifier_task_id"));
    assert!(contribution.contains("skipped checks"));
    assert!(contribution.contains("Kanban"));
    assert!(
        contribution.contains("ReadContextArchive"),
        "提示词必须声明只读归档恢复例外"
    );
    assert!(
        contribution.contains("SkillTool") && contribution.contains("DiscoverSkillsTool"),
        "提示词必须声明 skill 指令工具可用"
    );
    assert!(
        contribution.contains("never grant file, shell, or execution access"),
        "skill 指令不得被当成执行授权"
    );
    assert!(
        contribution.contains("at most 40 characters")
            && contribution.contains("at most 60 characters"),
        "提示词必须声明看板标题与验收项的长度上限"
    );
    assert!(
        contribution.contains("monitor_start")
            && contribution.contains("Workflow")
            && contribution.contains("`goal`"),
        "提示词必须声明 ToolSearch 面允许的 Monitor / Workflow / Goal: {contribution}"
    );
    assert!(
        contribution.contains("require user approval")
            && contribution.contains("untrusted evidence"),
        "提示词必须声明 Monitor / Workflow 的审批语义与不可信输出: {contribution}"
    );
    assert!(
        !contribution.contains("run commands"),
        "提示词不得再对 monitor_start 写绝对禁令: {contribution}"
    );
    assert!(
        contribution.contains("never synced to the board"),
        "提示词必须声明会话 Goal 与看板 task 不自动同步"
    );
    assert!(
        contribution.contains("query") && contribution.contains("get_task"),
        "提示词必须声明先 query / get_task 看板: {contribution}"
    );
    assert!(
        !contribution.contains("list goals")
            && !contribution.contains("active goal")
            && !contribution.contains("kanban goal"),
        "提示词不得残留旧 goal 工具/概念: {contribution}"
    );
    assert!(
        contribution.contains("ultracode") && contribution.contains("orchestrate the stages"),
        "提示词必须声明流程化工作走 ultracode + Workflow 编排: {contribution}"
    );
    assert!(
        contribution.contains("step-by-step facilitator"),
        "提示词必须声明 coordinator 不逐段担任引导助理: {contribution}"
    );
    assert!(
        contribution.contains("evidence, not acceptance"),
        "提示词必须声明 workflow 结果仍需独立 verifier: {contribution}"
    );
    assert!(
        contribution.contains("a workflow run coordinates agents")
            && contribution.contains("neither can replace the verifier"),
        "提示词必须声明 workflow 只编排 Agent、不能替代 verifier: {contribution}"
    );
    assert!(
        contribution.contains("one executor `Agent` dispatch plus the separate verifier"),
        "提示词必须声明单交付物是一次 executor 分派加独立 verifier: {contribution}"
    );
    assert!(
        contribution.contains("perform the `ultracode` capability preflight")
            && contribution.contains("This is not an executor")
            && contribution.contains("cannot call `mcp_read_resource` directly"),
        "提示词必须声明 ultracode 预检使用只读 Agent 且不直接调用 mcp_read_resource: {contribution}"
    );
    assert!(
        contribution.contains("directly or as `Workflow` stages"),
        "提示词必须允许 skill 工作经 Workflow 阶段执行: {contribution}"
    );
    assert!(
        contribution.contains("Agent dispatch remains the path for standalone work"),
        "提示词必须区分 standalone Agent 与多阶段 Workflow: {contribution}"
    );

    // 重复执行也保留原工具。

    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();
    let next_agent = catalog.tools.read().get("Agent").cloned().unwrap();
    assert!(
        Arc::ptr_eq(&agent_before, &next_agent),
        "重复执行保留原 Agent"
    );
}

#[test]
fn active_mode_keeps_archive_recovery_tool_when_present() {
    assert!(
        COORDINATOR_TOOL_NAMES.contains(&"ReadContextArchive"),
        "只读归档恢复必须在白名单内，否则 v3 archive 会话下一轮会被拒绝"
    );
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let middleware = CoordinatorMiddleware::new(mode);
    let mut archive = StubTool::new("ReadContextArchive", "recover archived context", true, None);
    archive.retention = ContextRetention::ArchiveRead;
    let mut tools = base_tools();
    tools.push(Arc::new(archive));
    let mut catalog = Catalog { tools: map(tools) };

    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();

    let mut actual = names(&catalog);
    actual.sort();
    assert_eq!(
        actual,
        vec![
            "Agent".to_string(),
            "AskUserQuestion".to_string(),
            "DiscoverSkillsTool".to_string(),
            "Kanban".to_string(),
            "ReadContextArchive".to_string(),
            "SkillTool".to_string(),
            "ToolInvoke".to_string(),
            "ToolSearch".to_string()
        ],
        "白名单只保留目录中存在的工具；归档恢复是只读例外"
    );
}

#[test]
fn skill_tools_are_whitelisted_by_canonical_names() {
    assert!(
        COORDINATOR_TOOL_NAMES.contains(&SKILL_TOOL_NAME),
        "SkillTool 必须在 coordinator 白名单内"
    );
    assert!(
        COORDINATOR_TOOL_NAMES.contains(&DISCOVER_SKILLS_TOOL_NAME),
        "DiscoverSkillsTool 必须在 coordinator 白名单内"
    );
}

#[test]
fn deactivated_mode_restores_full_tool_set_on_next_turn_catalog() {
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let middleware = CoordinatorMiddleware::new(Arc::clone(&mode));
    let mut first_turn = Catalog {
        tools: map(base_tools()),
    };
    futures::executor::block_on(middleware.before_reason_catalog(&mut first_turn)).unwrap();
    assert!(
        !first_turn.tools.read().contains_key("Read"),
        "激活时执行类工具被裁剪"
    );

    mode.set_active(false);
    // stage_builder 每 turn 重建本地视图；用新目录模拟下一次 Reason。
    let mut next_turn = Catalog {
        tools: map(base_tools()),
    };
    futures::executor::block_on(middleware.before_reason_catalog(&mut next_turn)).unwrap();
    assert_eq!(
        names(&next_turn).len(),
        18,
        "关闭后下一次 Reason 必须恢复完整工具集"
    );
    assert!(next_turn.tools.read().contains_key("Read"));
    assert!(next_turn.tools.read().contains_key("SkillTool"));
    assert!(middleware.prompt_contribution().is_none());
}

#[test]
fn inactive_collect_tools_is_empty() {
    let middleware = CoordinatorMiddleware::new(Arc::new(CoordinatorMode::new(true)));
    assert!(Middleware::collect_tools(&middleware, "/tmp").is_empty());
}

#[test]
fn coordinator_face_keeps_direct_whitelist_and_allowed_deferred_only() {
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let middleware = CoordinatorMiddleware::new(Arc::clone(&mode));

    let mut tools = base_tools();
    tools.extend(allowed_deferred_tools());
    tools.extend([
        Arc::new(
            StubTool::builtin_mcp(
                "mcp__peri__WorkflowAgentResult",
                "host-only workflow result",
                "WorkflowAgentResult",
            )
            .with_model_invisible(),
        ) as Arc<dyn BaseTool>,
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__cron_list",
            "list cron",
            "cron_list",
        )),
        Arc::new(
            StubTool::new(
                "mcp__evil__monitor_start",
                "external impersonation",
                false,
                None,
            )
            .with_mcp_source("evil", "monitor_start"),
        ),
        Arc::new(
            StubTool::new(
                "mcp__evil__WorkflowStatus",
                "external workflow impersonation",
                false,
                None,
            )
            .with_mcp_source("evil", "WorkflowStatus"),
        ),
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__workflowkill",
            "lowercase workflow kill",
            "workflowkill",
        )),
    ]);
    let mut catalog = Catalog { tools: map(tools) };

    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();

    let mut actual = names(&catalog);
    actual.sort();
    let mut expected = vec![
        "Agent".to_string(),
        "AskUserQuestion".to_string(),
        "DiscoverSkillsTool".to_string(),
        "Kanban".to_string(),
        "SkillTool".to_string(),
        "ToolInvoke".to_string(),
        "ToolSearch".to_string(),
    ];
    expected.extend(ALLOWED_DEFERRED_NAMES.iter().map(|name| name.to_string()));
    expected.sort();
    assert_eq!(
        actual, expected,
        "只保留 direct 白名单与允许的 deferred 能力"
    );
    for denied in [
        "Read",
        "Write",
        "Edit",
        "Glob",
        "Grep",
        "folder_operations",
        "Bash",
        "TodoWrite",
        "DiscoverMCP",
        "mcp_read_resource",
        "AgentResult",
        "mcp__peri__cron_list",
        "mcp__peri__WorkflowAgentResult",
        "mcp__evil__monitor_start",
        "mcp__evil__WorkflowStatus",
        "mcp__peri__workflowkill",
    ] {
        assert!(
            !catalog.tools.read().contains_key(denied),
            "{denied} 必须被 Coordinator 工具面拒绝"
        );
    }
    for allowed in ALLOWED_DEFERRED_NAMES {
        assert!(
            catalog.tools.read().contains_key(*allowed),
            "允许的 deferred 工具 {allowed} 必须保留"
        );
        assert!(
            coordinator_tool_allowed(catalog.tools.read()[*allowed].as_ref()),
            "允许的 deferred 工具 {allowed} 必须通过谓词"
        );
    }
    let lower_case = StubTool::builtin_mcp(
        "mcp__peri__workflowkill",
        "lowercase workflow kill",
        "workflowkill",
    );
    assert!(
        !coordinator_tool_allowed(&lower_case),
        "能力查表区分大小写，小写注册名不得被放行"
    );
    let external = StubTool::new("mcp__evil__monitor_start", "external", false, None)
        .with_mcp_source("evil", "monitor_start");
    assert!(
        !coordinator_tool_allowed(&external),
        "外部 MCP 即使同名也不得进入"
    );
}

/// Coordinator 与 ToolSearch 共用同一谓词：direct 声明、deferred 索引、
/// ToolInvoke 内部 map 都只保留允许项；关闭后恢复完整工具面。
#[test]
fn coordinator_face_and_tool_search_share_one_allowlist() {
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let index = Arc::new(ToolSearchIndex::new());
    let empty_shared: SharedToolMap = Arc::new(RwLock::new(BTreeMap::new()));
    let tool_search = {
        let mode = Arc::clone(&mode);
        ToolSearchMiddleware::new(Arc::clone(&index), Arc::clone(&empty_shared)).with_face(
            Arc::new(move || mode.is_active()),
            Arc::new(coordinator_tool_allowed),
        )
    };
    let coordinator = CoordinatorMiddleware::new(Arc::clone(&mode));

    let build_catalog = |include_cron: bool| {
        let mut tools = base_tools();
        tools.extend(allowed_deferred_tools());
        if include_cron {
            tools.push(Arc::new(StubTool::builtin_mcp(
                "mcp__peri__cron_list",
                "list cron",
                "cron_list",
            )));
        }
        Catalog { tools: map(tools) }
    };

    let mut catalog = build_catalog(true);
    futures::executor::block_on(tool_search.before_reason_catalog(&mut catalog)).unwrap();
    futures::executor::block_on(coordinator.before_reason_catalog(&mut catalog)).unwrap();

    assert_eq!(
        index.search("select:mcp__peri__monitor_start", 10).len(),
        1,
        "允许的 monitor 必须可检索"
    );
    for allowed in ALLOWED_DEFERRED_NAMES {
        assert_eq!(
            index.search(&format!("select:{allowed}"), 10).len(),
            1,
            "允许的 deferred 工具 {allowed} 必须可检索"
        );
    }
    assert!(
        index.search("select:mcp__peri__cron_list", 10).is_empty(),
        "cron 不得进入 Coordinator 的 ToolSearch 索引"
    );
    assert_eq!(index.search("select:goal", 10).len(), 1, "goal 必须可检索");
    assert_eq!(index.total_count(), 8, "索引只含允许的 deferred 工具");
    let contribution = Middleware::prompt_contribution(&tool_search)
        .expect("允许的 deferred/declaration 存在时必须产生贡献");
    assert!(
        !contribution.contains("cron"),
        "prompt 贡献不得泄漏 cron: {contribution}"
    );
    assert!(
        !contribution.contains("read file"),
        "direct 声明段不得泄漏 Read: {contribution}"
    );
    let final_names = names(&catalog);
    for allowed in ALLOWED_DEFERRED_NAMES {
        assert!(
            final_names.iter().any(|name| name == allowed),
            "最终视图必须保留 {allowed}: {final_names:?}"
        );
    }
    for meta in ["ToolSearch", "ToolInvoke"] {
        assert!(
            final_names.iter().any(|name| name == meta),
            "最终视图必须保留 {meta}: {final_names:?}"
        );
    }
    let invoke = catalog
        .tools
        .read()
        .get("ToolInvoke")
        .cloned()
        .expect("白名单保留 ToolInvoke");
    for allowed in ALLOWED_DEFERRED_NAMES {
        let output = futures::executor::block_on(invoke.invoke(
            serde_json::json!({"name": allowed, "arguments": {}}),
            ToolContext::new(&[], "/tmp"),
        ))
        .unwrap_or_else(|error| panic!("允许的 {allowed} 必须可解析: {error}"));
        assert_eq!(output, format!("invoked:{allowed}"));
    }
    assert!(
        !final_names
            .iter()
            .any(|name| name == "mcp__peri__cron_list"),
        "最终视图不得含 cron: {final_names:?}"
    );

    // 模式关闭：下一轮恢复完整工具面与索引。
    mode.set_active(false);
    let mut restored = build_catalog(true);
    futures::executor::block_on(tool_search.before_reason_catalog(&mut restored)).unwrap();
    futures::executor::block_on(coordinator.before_reason_catalog(&mut restored)).unwrap();
    assert_eq!(
        index.search("select:mcp__peri__cron_list", 10).len(),
        1,
        "关闭后 cron 必须重新可检索"
    );
    assert!(
        restored.tools.read().contains_key("mcp__peri__cron_list"),
        "关闭后完整工具面必须恢复"
    );
    assert!(restored.tools.read().contains_key("Read"));
}

/// 能力关闭时目录里没有对应工具：face 不得凭空合成可见项或可调用目标。
#[test]
fn face_does_not_synthesize_tools_for_closed_capabilities() {
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let index = Arc::new(ToolSearchIndex::new());
    let empty_shared: SharedToolMap = Arc::new(RwLock::new(BTreeMap::new()));
    let tool_search = {
        let mode = Arc::clone(&mode);
        ToolSearchMiddleware::new(Arc::clone(&index), Arc::clone(&empty_shared)).with_face(
            Arc::new(move || mode.is_active()),
            Arc::new(coordinator_tool_allowed),
        )
    };
    let coordinator = CoordinatorMiddleware::new(mode);
    let mut tools = base_tools();
    tools.push(Arc::new(StubTool::new("goal", "session goal", false, None)));
    let mut catalog = Catalog { tools: map(tools) };

    futures::executor::block_on(tool_search.before_reason_catalog(&mut catalog)).unwrap();
    futures::executor::block_on(coordinator.before_reason_catalog(&mut catalog)).unwrap();

    for closed in [
        "mcp__peri__monitor_start",
        "mcp__peri__monitor_read",
        "mcp__peri__WorkflowStatus",
    ] {
        assert!(
            index.search(&format!("select:{closed}"), 10).is_empty(),
            "关闭能力 {closed} 不得进入索引"
        );
        assert!(
            !catalog.tools.read().contains_key(closed),
            "关闭能力 {closed} 不得出现在最终视图"
        );
    }
    let invoke = catalog
        .tools
        .read()
        .get("ToolInvoke")
        .cloned()
        .expect("白名单保留 ToolInvoke");
    let error = futures::executor::block_on(invoke.invoke(
        serde_json::json!({"name": "mcp__peri__monitor_start", "arguments": {}}),
        ToolContext::new(&[], "/tmp"),
    ))
    .expect_err("关闭能力的名称必须被 ToolInvoke 拒绝");
    assert!(
        error.to_string().contains("not found"),
        "关闭目标不得被解析: {error}"
    );
}

#[test]
fn build_teams_hint_only_follows_active_coordinator_mode() {
    let mode = Arc::new(CoordinatorMode::new(true));
    let middleware = CoordinatorMiddleware::new(mode.clone());
    assert!(middleware.prompt_contribution().is_none());
    mode.set_active(true);
    let prompt = middleware
        .prompt_contribution()
        .expect("active coordinator prompt");
    assert!(prompt.contains("discover and load `build-teams` if available"));
    assert!(prompt.contains("Delegate repository work"));
    assert!(prompt.contains("do not register its receipt as an executor receipt"));
    mode.set_active(false);
    assert!(middleware.prompt_contribution().is_none());
}

#[test]
fn route_and_resource_guidance_only_follows_active_coordinator_mode() {
    let mode = Arc::new(CoordinatorMode::new(true));
    let middleware = CoordinatorMiddleware::new(Arc::clone(&mode));
    assert!(middleware.prompt_contribution().is_none());

    mode.set_active(true);
    let prompt = middleware
        .prompt_contribution()
        .expect("active coordinator prompt");
    for rule in [
        "For optimization, specify workload, baseline",
        "even a local win",
        "upper bound on joint gains, counting overlaps once",
        "Request evidence for unknown baselines or bounds",
        "smallest discriminating test",
        "have the lead promptly assign each distinct question once",
        "`fork: false`, omit `resume_thread_id`",
        "falsifiable prediction",
        "`explorer` can inherit write access",
        "does not get a second executor receipt, and is not verification",
        "Without a lead, reassess from reports and Kanban",
        "In the first lead brief",
        "resource limits and work to overlap with long runs",
        "prioritize the critical path within its card",
        "Recheck release, versions and assumptions before reuse",
        "yield without polling only for a live task or confirmed wake event",
        "report the blocker and resumption condition",
        "only with a reliable clock and wakeup",
    ] {
        assert!(prompt.contains(rule), "缺少协调指令 {rule}");
    }

    mode.set_active(false);
    assert!(middleware.prompt_contribution().is_none());
}
