//! CoordinatorMiddleware 工具白名单、Agent 描述替换与 ToolSearch 抑制门测试。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::RwLock;
use peri_agent::agent::stages::SharedToolMap;
use peri_agent::middleware::capabilities::CatalogState;
use peri_agent::middleware::Middleware;
use peri_agent::tools::{BaseTool, ContextRetention, ToolContext};

use super::{CoordinatorMiddleware, COORDINATOR_TOOL_NAMES};
use crate::tool_search::{ToolSearchIndex, ToolSearchMiddleware};
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::skills::{SkillToolAccess, DISCOVER_SKILLS_TOOL_NAME, SKILL_TOOL_NAME};

struct StubTool {
    name: &'static str,
    description: &'static str,
    direct: bool,
    namespace: Option<&'static str>,
    retention: ContextRetention,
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
        }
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
        Arc::new(StubTool::new("Read", "read file", true, None)),
        Arc::new(StubTool::new("Write", "write file", true, None)),
        Arc::new(StubTool::new("Bash", "run command", true, None)),
        Arc::new(StubTool::new("TodoWrite", "flat todo", true, None)),
    ]
}

fn names(catalog: &Catalog) -> Vec<String> {
    catalog.tools.read().keys().cloned().collect()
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

    assert_eq!(names(&catalog).len(), 9, "未激活时不得过滤工具");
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
fn active_mode_keeps_whitelist_and_replaces_agent_description() {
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
            "SkillTool".to_string()
        ],
        "激活后只保留目录中存在的白名单工具"
    );
    for execution_tool in ["Read", "Write", "Bash", "TodoWrite"] {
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
    assert!(!Arc::ptr_eq(&agent_before, &agent_after));
    assert_eq!(agent_after.name(), "Agent");
    assert_eq!(
        agent_after.parameters(),
        agent_parameters,
        "schema 不得改变"
    );
    assert!(agent_after.is_direct());
    assert_eq!(agent_after.context_retention(), ContextRetention::Preserve);
    assert!(agent_after.description().contains("task_id"));
    assert!(agent_after.description().contains("verifier"));

    let output = futures::executor::block_on(
        agent_after.invoke(serde_json::json!({}), ToolContext::new(&[], "/tmp")),
    )
    .unwrap();
    assert_eq!(output, "invoked:Agent", "invoke 必须逐方法委托原工具");

    let contribution = middleware
        .prompt_contribution()
        .expect("激活时应注入模式说明");
    assert!(contribution.contains("Coordinator Mode"));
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

    // 同一 turn 的后续 Reason 步复用本地视图：不得嵌套第二层包装。
    let wrapped = catalog.tools.read().get("Agent").cloned().unwrap();
    futures::executor::block_on(middleware.before_reason_catalog(&mut catalog)).unwrap();
    let wrapped_again = catalog.tools.read().get("Agent").cloned().unwrap();
    assert!(
        Arc::ptr_eq(&wrapped, &wrapped_again),
        "重复执行不得重新包装 Agent"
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
            "SkillTool".to_string()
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
        9,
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
fn tool_search_suppression_clears_contribution_and_recovers() {
    let suppressed = Arc::new(AtomicBool::new(true));
    let shared: SharedToolMap = map(vec![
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
        Arc::new(StubTool::new(
            "mcp__demo__hello",
            "deferred demo",
            false,
            Some("demo"),
        )),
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
    ]);
    let tool_search = {
        let flag = Arc::clone(&suppressed);
        ToolSearchMiddleware::new(Arc::new(ToolSearchIndex::new()), Arc::clone(&shared))
            .with_suppressed(Arc::new(move || flag.load(Ordering::SeqCst)))
    };

    // 第一轮先正常建立索引与贡献，确保抑制不是“从未有过贡献”的假阴性。
    suppressed.store(false, Ordering::SeqCst);
    let mut catalog = Catalog {
        tools: Arc::clone(&shared),
    };
    futures::executor::block_on(tool_search.before_reason_catalog(&mut catalog)).unwrap();
    assert!(Middleware::prompt_contribution(&tool_search).is_some());

    // 抑制：不重建、不贡献。
    suppressed.store(true, Ordering::SeqCst);
    futures::executor::block_on(tool_search.before_reason_catalog(&mut catalog)).unwrap();
    assert!(
        Middleware::prompt_contribution(&tool_search).is_none(),
        "抑制时不得返回 deferred 贡献"
    );

    // 解除抑制后必须恢复贡献（指纹已重置，不能因“索引仍是最新”而永久为空）。
    suppressed.store(false, Ordering::SeqCst);
    futures::executor::block_on(tool_search.before_reason_catalog(&mut catalog)).unwrap();
    assert!(
        Middleware::prompt_contribution(&tool_search).is_some(),
        "解除抑制后应重建 deferred 贡献"
    );

    // 再次抑制后由 Coordinator 过滤最终视图：ToolSearch/ToolInvoke 不得残留。
    suppressed.store(true, Ordering::SeqCst);
    futures::executor::block_on(tool_search.before_reason_catalog(&mut catalog)).unwrap();
    let coordinator = CoordinatorMiddleware::new({
        let mode = CoordinatorMode::new(true);
        mode.set_active(true);
        Arc::new(mode)
    });
    futures::executor::block_on(coordinator.before_reason_catalog(&mut catalog)).unwrap();
    let actual = names(&catalog);
    assert!(
        !actual
            .iter()
            .any(|n| n == "ToolSearch" || n == "ToolInvoke"),
        "最终视图不得含 ToolSearch/ToolInvoke: {actual:?}"
    );
    assert_eq!(actual.len(), 3);
}
