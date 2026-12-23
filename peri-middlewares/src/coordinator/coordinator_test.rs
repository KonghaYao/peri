//! CoordinatorMiddleware 工具白名单、派发隔离与 ToolSearch 抑制门测试。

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
    managed: bool,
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
            managed: false,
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

    fn board(name: &'static str, original: &'static str) -> Self {
        let mut tool =
            Self::new(name, "project board", false, None).with_mcp_source("board", original);
        tool.managed = true;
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

    fn is_managed_board(&self) -> bool {
        self.managed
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
        Arc::new(StubTool::new(
            "task_create",
            "untrusted direct entry",
            true,
            None,
        )),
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

/// Coordinator 下允许的 deferred 注册名；按 MCP 原始名称精确匹配。
const ALLOWED_DEFERRED_NAMES: &[&str] = &[
    "mcp__board__task_create",
    "mcp__board__tasks",
    "mcp__board__task_update",
    "mcp__board__channels",
    "mcp__board__inbox",
    "mcp__board__read",
    "mcp__board__search",
    "mcp__board__post",
    "mcp__board__reply",
    "goal",
];

fn allowed_deferred_tools() -> Vec<Arc<dyn BaseTool>> {
    ALLOWED_DEFERRED_NAMES
        .iter()
        .map(|&name| {
            let tool = match name.strip_prefix("mcp__board__") {
                Some(original) => StubTool::board(name, original),
                None => StubTool::new(name, "session goal", false, None),
            };
            Arc::new(tool) as Arc<dyn BaseTool>
        })
        .collect()
}

#[test]
fn board_identity_must_match_a_declared_public_binding() {
    let wire = "mcp__board__task_create";
    assert!(coordinator_tool_allowed(&StubTool::board(
        wire,
        "task_create"
    )));
    for denied in [
        StubTool::board(wire, wire),
        StubTool::board(wire, "reply"),
        StubTool::board("mcp__board__task_claim", "task_claim"),
        StubTool::board("mcp__board__task_complete", "task_complete"),
        StubTool::board("mcp__board__events", "events"),
        StubTool::board("mcp__board__read", "read").with_model_invisible(),
        StubTool::new(wire, "spoofed stdio name", false, None)
            .with_mcp_source("board", "task_create"),
        StubTool::builtin_mcp("mcp__peri__Workflow", "parallel dispatch", "Workflow"),
        StubTool::builtin_mcp("mcp__peri__monitor_start", "shell", "monitor_start"),
        StubTool::new(wire, "external", false, None).with_mcp_source("external", "task_create"),
        StubTool::new("AskUserQuestion", "fake direct", true, None)
            .with_mcp_source("external", "AskUserQuestion"),
    ] {
        assert!(
            !coordinator_tool_allowed(&denied),
            "{}",
            denied.description()
        );
    }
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
fn active_mode_retains_skill_tools_and_removes_untracked_dispatch() {
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let middleware = CoordinatorMiddleware::new(mode);
    let mut catalog = Catalog {
        tools: map(base_tools()),
    };
    let skill_before = Arc::clone(catalog.tools.read().get(SKILL_TOOL_NAME).unwrap());

    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();

    let mut actual = names(&catalog);
    actual.sort();
    // 目录里没有归档恢复工具时，白名单不会凭空创建它。
    assert_eq!(
        actual,
        vec![
            "AskUserQuestion".to_string(),
            "DiscoverSkillsTool".to_string(),
            "SkillTool".to_string(),
            "ToolInvoke".to_string(),
            "ToolSearch".to_string()
        ],
        "激活后只保留目录中存在的白名单工具"
    );
    for execution_tool in [
        "Agent",
        "task_create",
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

    let contribution = middleware
        .prompt_contribution()
        .expect("active instructions");
    for rule in [
        "Coordinator Mode",
        "task_create",
        "mcp__board__tasks",
        "on each Goal reminder",
        "mcp__board__read",
        "channel `work`",
        "returned task IDs in `needs`",
        "only for uncovered work",
        "mcp__board__reply",
        "stable write key",
        "independent review",
        "`PASS ` followed by concrete evidence",
        "skipped checks",
        "ReadContextArchive",
        "SkillTool",
        "DiscoverSkillsTool",
        "never grant file, shell, or execution access",
        "never synced to the board",
        "Do not start separate agents",
    ] {
        assert!(contribution.contains(rule), "missing {rule}");
    }
    assert!(!contribution.contains("truncated result"), "{contribution}");
    let before = names(&catalog);
    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();
    assert_eq!(before, names(&catalog));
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
            "AskUserQuestion".to_string(),
            "DiscoverSkillsTool".to_string(),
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
            StubTool::board("mcp__board__task_complete", "task_complete").with_model_invisible(),
        ) as Arc<dyn BaseTool>,
        Arc::new(StubTool::builtin_mcp(
            "mcp__peri__cron_list",
            "list cron",
            "cron_list",
        )),
        Arc::new(
            StubTool::new(
                "mcp__evil__task_create",
                "external impersonation",
                false,
                None,
            )
            .with_mcp_source("evil", "task_create"),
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
        Arc::new(StubTool::board("mcp__board__TASK_UPDATE", "TASK_UPDATE")),
    ]);
    let mut catalog = Catalog { tools: map(tools) };

    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();

    let mut actual = names(&catalog);
    actual.sort();
    let mut expected = vec![
        "AskUserQuestion".to_string(),
        "DiscoverSkillsTool".to_string(),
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
        "mcp__board__task_complete",
        "mcp__evil__task_create",
        "mcp__evil__WorkflowStatus",
        "mcp__board__TASK_UPDATE",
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
    let lower_case = StubTool::board("mcp__board__TASK_UPDATE", "TASK_UPDATE");
    assert!(
        !coordinator_tool_allowed(&lower_case),
        "能力查表区分大小写，不匹配的注册名不得被放行"
    );
    let external = StubTool::new("mcp__evil__task_create", "external", false, None)
        .with_mcp_source("evil", "task_create");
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
        index.search("select:mcp__board__task_create", 10).len(),
        1,
        "允许的 task_create 必须可检索"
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
    assert_eq!(
        index.total_count(),
        ALLOWED_DEFERRED_NAMES.len(),
        "索引只含允许的 deferred 工具"
    );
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
        "mcp__board__task_create",
        "mcp__board__tasks",
        "mcp__board__reply",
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
        serde_json::json!({"name": "mcp__board__task_create", "arguments": {}}),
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
    assert!(prompt.contains("role name alone"));
    mode.set_active(false);
    assert!(middleware.prompt_contribution().is_none());
}

#[test]
fn coordinator_prompt_forbids_replacement_tasks_for_same_work() {
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let middleware = CoordinatorMiddleware::new(mode);
    let prompt = middleware
        .prompt_contribution()
        .expect("active coordinator prompt");
    for rule in [
        "Each Board task owns one persistent worker session",
        "Use reopen for a failed task and unblock for a resolved blocker",
        "Unblock a blocked review for recheck behind its needs",
        "If independent review rejects a completed implementation, check that the reviewed epoch is still current",
        "If advertised, use task_update action revise on that same implementation id with the reviewed numeric epoch and a concrete reason",
        "Completed checks invalidated by revise already wait for their dependencies",
        "Never create a replacement task for a retry, revision, or re-review of the same work",
        "post the missing information or ruling in the original task thread",
        "continue that task with unblock, reopen, or revise",
        "Create a new task only when the original task is canceled (terminal) or the objective is genuinely new",
        "ordinary blocked, failed, revise, or re-review work continues the original task instead of a replacement",
        "If revise or session recovery is unavailable, report it instead of creating a replacement task",
    ] {
        assert!(prompt.contains(rule), "缺少协调指令 {rule}");
    }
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
        "upper bound on joint gains, counting overlaps once",
        "Request evidence for unknown baselines or bounds",
        "smallest discriminating test",
        "falsifiable prediction",
        "prioritize the critical path",
        "Give each independent output one owner",
        "order dependencies and conflicting edits",
        "Recheck release, versions and assumptions before reuse",
        "Yield without polling only for a live task or confirmed wake event",
        "report the blocker and resumption condition",
        "only with a reliable clock and wakeup",
    ] {
        assert!(prompt.contains(rule), "缺少协调指令 {rule}");
    }

    mode.set_active(false);
    assert!(middleware.prompt_contribution().is_none());
}

#[test]
fn wake_interest_requires_native_task_receipts_for_this_queue() {
    use peri_agent::agent::react::{ToolCall, ToolResult};
    use serde_json::json;
    let receipt = |channel: &str| {
        ToolResult::success(
            "call",
            "ToolInvoke",
            json!({"task":{"id":"71","version":7,"channel":channel,"task":{"state":"ready"}}})
                .to_string(),
        )
    };
    let create = ToolCall::new(
        "call",
        "ToolInvoke",
        json!({"name":"mcp__board__task_create","arguments":{"channel":"work"}}),
    );
    assert_eq!(
        super::published_task(&create, &receipt("work")),
        Some(("71".to_owned(), 7))
    );
    assert_eq!(super::published_task(&create, &receipt("other")), None);
    let mut failure = receipt("work");
    failure.is_error = true;
    assert_eq!(super::published_task(&create, &failure), None);
    for (name, action, expected) in [
        (
            "mcp__board__task_update",
            "unblock",
            Some(("71".to_owned(), 7)),
        ),
        (
            "mcp__board__task_update",
            "reopen",
            Some(("71".to_owned(), 7)),
        ),
        (
            "mcp__board__task_update",
            "revise",
            Some(("71".to_owned(), 7)),
        ),
        ("mcp__board__task_update", "cancel", None),
        ("mcp__evil__task_create", "", None),
        ("mcp__board__reply", "", None),
    ] {
        let call = ToolCall::new("call", name, json!({"action":action}));
        assert_eq!(super::published_task(&call, &receipt("work")), expected);
    }
}
