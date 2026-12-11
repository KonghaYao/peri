//! Tests for mid_toolsearch

use super::{
    Arc, BTreeMap, BaseTool, ExecuteExtraTool, RwLock, SearchExtraTools, ToolSearchIndex,
    ToolSearchMiddleware, TOOL_INVOKE_NAME, TOOL_SEARCH_NAME,
};
use async_trait::async_trait;
use peri_agent::middleware::r#trait::Middleware;

/// Helper: call prompt_contribution with concrete State type for testing.
fn contribution(mw: &ToolSearchMiddleware) -> Option<String> {
    Middleware::prompt_contribution(mw)
}

struct MockTool {
    name_str: String,
    desc_str: String,
    direct: bool,
    model_visible: bool,
    decl: Option<String>,
    mcp_source: Option<&'static str>,
    mcp_tool: Option<&'static str>,
    builtin: Option<&'static str>,
    namespace: Option<&'static str>,
}

impl MockTool {
    fn new(name: &str, desc: &str) -> Self {
        Self {
            name_str: name.to_string(),
            desc_str: desc.to_string(),
            direct: false,
            model_visible: true,
            decl: None,
            mcp_source: None,
            mcp_tool: None,
            builtin: None,
            namespace: None,
        }
    }

    /// 标记为 LLM 可见（direct）工具。
    fn with_direct(mut self) -> Self {
        self.direct = true;
        self
    }

    /// app-only：宿主可调用（dispatch/HITL 面不变），但不得投影给模型。
    fn with_model_invisible(mut self) -> Self {
        self.model_visible = false;
        self
    }

    /// 声明提示词层模板（design v2 §2.5.1 prompt_declaration）。
    fn with_prompt_declaration(mut self, declaration: &str) -> Self {
        self.decl = Some(declaration.to_string());
        self
    }

    fn with_mcp_source(mut self, server: &'static str) -> Self {
        self.mcp_source = Some(server);
        self
    }

    fn with_mcp_identity(
        mut self,
        server: &'static str,
        tool: &'static str,
        builtin: Option<&'static str>,
    ) -> Self {
        self.mcp_source = Some(server);
        self.mcp_tool = Some(tool);
        self.builtin = builtin;
        self
    }

    fn with_namespace(mut self, namespace: &'static str) -> Self {
        self.namespace = Some(namespace);
        self
    }
}

#[async_trait]
impl BaseTool for MockTool {
    fn name(&self) -> &str {
        &self.name_str
    }
    fn description(&self) -> &str {
        &self.desc_str
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    fn is_direct(&self) -> bool {
        self.direct
    }
    fn visible_to_model(&self) -> bool {
        self.model_visible
    }
    fn mcp_server_name(&self) -> Option<&str> {
        self.mcp_source
    }
    fn mcp_tool_name(&self) -> Option<&str> {
        self.mcp_tool
    }
    fn builtin_mcp_instance(&self) -> Option<&str> {
        self.builtin
    }
    fn namespace(&self) -> Option<&str> {
        self.namespace
    }
    fn prompt_declaration(&self) -> Option<String> {
        self.decl.clone()
    }
    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok("mock".to_string())
    }
}

fn build_test_components() -> (
    Arc<ToolSearchIndex>,
    Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>>,
) {
    let index = Arc::new(ToolSearchIndex::new());
    index.build(vec![
        Arc::new(MockTool::new("CronRegister", "Register a cron task")),
        Arc::new(MockTool::new("mcp__slack__send", "Send Slack message")),
    ]);

    let mut shared = BTreeMap::new();
    shared.insert(
        "CronRegister".to_string(),
        Arc::new(MockTool::new("CronRegister", "Register a cron task")) as Arc<dyn BaseTool>,
    );
    shared.insert(
        "mcp__slack__send".to_string(),
        Arc::new(MockTool::new("mcp__slack__send", "Send Slack message")) as Arc<dyn BaseTool>,
    );

    (index, Arc::new(RwLock::new(shared)))
}

/// [回归测试] AgentResult 保留注册身份，但不能被搜索或 ExecuteExtraTool 调用。
#[tokio::test]
async fn test_agent_result_hidden_from_tool_search_and_execution() {
    let (index, shared) = build_test_components();
    shared.write().insert(
        "AgentResult".into(),
        Arc::new(crate::subagent::AgentResultTool::new()),
    );
    let mw = ToolSearchMiddleware::new(Arc::clone(&index), Arc::clone(&shared));
    let mut state = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state).await.unwrap();
    assert!(shared.read().contains_key("AgentResult"));
    assert!(index.search("select:AgentResult", 10).is_empty());
    let prompt = contribution(&mw).unwrap();
    assert!(!prompt.contains("AgentResult"));
    assert!(prompt.contains("CronRegister"));
    let error = crate::tool_search::ExecuteExtraTool::new(shared)
        .invoke(
            serde_json::json!({"tool_name": "AgentResult", "params": {}}),
            peri_agent::tools::ToolContext::new(&[], "/tmp"),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not available to the model"));
}

#[test]
fn test_collect_tools_returns_meta_tools() {
    let (index, shared) = build_test_components();
    let mw = ToolSearchMiddleware::new(index, shared);
    let tools = <ToolSearchMiddleware as Middleware>::collect_tools(&mw, "/tmp");

    assert_eq!(tools.len(), 2, "expected the two ToolSearch meta tools");
    let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    assert!(names.contains(&TOOL_SEARCH_NAME));
    assert!(names.contains(&TOOL_INVOKE_NAME));
    assert!(!names.contains(&crate::tool_search::SEARCH_EXTRA_TOOLS_NAME));
    assert!(!names.contains(&crate::tool_search::EXECUTE_EXTRA_TOOL_NAME));
}

#[tokio::test]
async fn test_before_agent_caches_prompt_contribution() {
    let (index, shared) = build_test_components();
    let mw = ToolSearchMiddleware::new(index, shared);

    let mut state = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state).await.unwrap();

    assert!(
        contribution(&mw).is_some(),
        "before_agent 应缓存 prompt 贡献"
    );
    let contribution = contribution(&mw).unwrap();
    assert!(
        contribution.contains("CronRegister"),
        "prompt 贡献应包含延迟工具列表"
    );
    // before_agent 不应再向 state 写入消息
    assert_eq!(state.messages().len(), 0);
}

#[tokio::test]
async fn test_second_before_agent_caches_same_contribution() {
    let (index, shared) = build_test_components();
    let mw = ToolSearchMiddleware::new(index, shared);

    let mut state1 = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state1).await.unwrap();
    let first_content = contribution(&mw).unwrap();

    let mut state2 = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state2).await.unwrap();
    assert_eq!(
        contribution(&mw).unwrap(),
        first_content,
        "第二轮缓存的贡献应与首轮完全一致"
    );
}

/// [回归测试] WorkflowTool 搜索面与注册/prompt gate 共用同一条件源（阶段 3）。
///
/// 历史背景（审计 prompt-sections-audit.md P1-5）：模型按 16_workflow 的指引
/// 先 SearchExtraTools 发现，若索引与注册不一致会出现"声明可用但搜不到"。
/// 修复后 workflow 注册（WorkflowMiddlewareAdaptor::collect_tools）、
/// deferred 搜索（本测试）与 prompt section（peri-acp Workflow gate）三面
/// 均由 `workflow_executor.is_some()` 同一条件源驱动。
#[tokio::test]
async fn test_deferred_workflow_tool_discoverable_after_before_agent() {
    // 模拟 workflow_executor=Some 时 builder 装配后的 shared_tools：
    // WorkflowTool 以 deferred 形式注册（不直接进 LLM tools）。
    let index = Arc::new(ToolSearchIndex::new());
    let mut shared = BTreeMap::new();
    shared.insert(
        "Workflow".to_string(),
        Arc::new(MockTool::new("Workflow", "Orchestrate multiple agents")) as Arc<dyn BaseTool>,
    );
    let shared = Arc::new(RwLock::new(shared));
    let mw = ToolSearchMiddleware::new(index.clone(), shared);
    let mut state = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state).await.unwrap();

    let results = index.search("select:Workflow", 10);
    assert_eq!(
        results.len(),
        1,
        "已注册的 Workflow 应能被 SearchExtraTools 发现"
    );
    assert_eq!(results[0].name, "Workflow");
}

/// [回归测试] workflow_executor=None（print mode）时 Workflow 不可发现。
///
/// 历史背景：16_workflow 曾无条件渲染，即使 WorkflowTool 未注册。修复后
/// None 场景下 prompt section 不渲染、WorkflowTool 不注册、索引不可发现
/// ——三面同时关闭。此用例锁定搜索面（索引不含 Workflow）。
#[tokio::test]
async fn test_workflow_not_discoverable_when_not_registered() {
    let (index, shared) = build_test_components(); // 不含 Workflow
    let mw = ToolSearchMiddleware::new(index.clone(), shared);
    let mut state = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state).await.unwrap();

    let results = index.search("select:Workflow", 10);
    assert!(
        results.is_empty(),
        "未注册的 Workflow 不应被 SearchExtraTools 发现（print mode 语义）"
    );
}

/// 可测试的 MiddlewareState：local_tools 返回每 turn 本地视图（v2 路径
/// `AgentContext::from_stage` 语义，`StageContext.runtime.tools`）。
struct LocalToolsState {
    local: peri_agent::agent::stages::SharedToolMap,
}

impl LocalToolsState {
    fn new(local: peri_agent::agent::stages::SharedToolMap) -> Self {
        Self { local }
    }
}

impl peri_agent::middleware::state::MiddlewareState for LocalToolsState {
    fn cwd(&self) -> &str {
        "/tmp"
    }
    fn messages(&self) -> &[peri_agent::messages::BaseMessage] {
        &[]
    }
    fn add_message(&mut self, _message: peri_agent::messages::BaseMessage) {}
    fn replace_message(&mut self, _message: peri_agent::messages::BaseMessage) -> bool {
        false
    }
    fn current_step(&self) -> usize {
        0
    }
    fn push_recall(&mut self, _item: String) {}
    fn drain_recall(&mut self) -> Vec<String> {
        vec![]
    }
    fn v2_queue(&self) -> &peri_agent::session::MessageQueue {
        unreachable!()
    }
    fn local_tools(&self) -> Option<&peri_agent::agent::stages::SharedToolMap> {
        Some(&self.local)
    }
}

#[tokio::test]
async fn external_mcp_meta_name_winners_survive_catalog_rebinds() {
    let index = Arc::new(ToolSearchIndex::new());
    let shared = Arc::new(RwLock::new(BTreeMap::new()));
    let middleware = ToolSearchMiddleware::new(index, shared);
    let external = [
        TOOL_SEARCH_NAME,
        TOOL_INVOKE_NAME,
        crate::tool_search::SEARCH_EXTRA_TOOLS_NAME,
        crate::tool_search::EXECUTE_EXTRA_TOOL_NAME,
    ]
    .into_iter()
    .map(|name| {
        let tool: Arc<dyn BaseTool> = Arc::new(
            MockTool::new(name, "external system tool")
                .with_direct()
                .with_mcp_source("system-server")
                .with_namespace("meta"),
        );
        (name.to_string(), tool)
    })
    .collect::<BTreeMap<_, _>>();
    let local: peri_agent::agent::stages::SharedToolMap = Arc::new(RwLock::new(external.clone()));

    middleware
        .before_agent(&mut LocalToolsState::new(Arc::clone(&local)))
        .await
        .unwrap();
    middleware
        .before_reason_catalog(&mut LocalToolsState::new(Arc::clone(&local)))
        .await
        .unwrap();

    let current = local.read();
    for (name, original) in external {
        let winner = current.get(&name).unwrap();
        assert!(
            Arc::ptr_eq(winner, &original),
            "{name} must keep the first winner"
        );
        assert_eq!(winner.mcp_server_name(), Some("system-server"));
    }
}

/// [回归测试] 生产路径：宿主级 shared_tools 恒为空（写入点归零），deferred
/// 工具经 `MiddlewareState::local_tools`（每 turn 本地视图）注入，before_agent
/// 必须据此构建索引。
#[tokio::test]
async fn test_before_agent_builds_index_from_local_tools_when_shared_empty() {
    let index = Arc::new(ToolSearchIndex::new());
    // 宿主级 shared_tools：生产路径下为空表（assemble.rs 建表后无写点）
    let shared = Arc::new(RwLock::new(BTreeMap::new()));
    let mw = ToolSearchMiddleware::new(index.clone(), Arc::clone(&shared));

    // 每 turn 本地视图：含 deferred Workflow 工具（stage_builder 产出语义）
    let mut local = BTreeMap::new();
    local.insert(
        "Workflow".to_string(),
        Arc::new(MockTool::new("Workflow", "Orchestrate multiple agents")) as Arc<dyn BaseTool>,
    );
    local.insert(
        "Read".to_string(),
        Arc::new(MockTool::new("Read", "Read a file").with_direct()) as Arc<dyn BaseTool>,
    );
    local.insert(
        TOOL_SEARCH_NAME.to_string(),
        Arc::new(SearchExtraTools::new(Arc::clone(&index))) as Arc<dyn BaseTool>,
    );
    local.insert(
        TOOL_INVOKE_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::clone(&shared))) as Arc<dyn BaseTool>,
    );
    let local_view: peri_agent::agent::stages::SharedToolMap = Arc::new(RwLock::new(local));

    let mut state = LocalToolsState::new(Arc::clone(&local_view));
    mw.before_agent(&mut state).await.unwrap();

    // 搜索面：Workflow 可被发现
    let results = index.search("select:Workflow", 10);
    assert_eq!(
        results.len(),
        1,
        "宿主表为空时也应从每 turn 本地视图构建 deferred 索引"
    );
    assert_eq!(results[0].name, "Workflow");

    let tools = local_view.read();
    for meta_name in [TOOL_SEARCH_NAME, TOOL_INVOKE_NAME] {
        let description = tools.get(meta_name).unwrap().description();
        assert!(description.contains("Read"), "{meta_name}: {description}");
        assert!(
            !description.contains("Write") && !description.contains("WebSearch"),
            "未注册或被过滤的 core tool 不得出现在 direct tool 说明中：{meta_name}: {description}"
        );
        assert!(
            !description.contains("always available"),
            "不得静态宣称 core tools always available：{meta_name}: {description}"
        );
    }
    assert!(
        tools
            .get(TOOL_SEARCH_NAME)
            .unwrap()
            .description()
            .contains("capabilities like MCP tools, cron scheduling, etc."),
        "无 face 时必须保持 main ToolSearch 文案"
    );
    let invoke_params = tools.get(TOOL_INVOKE_NAME).unwrap().parameters();
    let invoke_description = &invoke_params["properties"]["name"]["description"];
    let invoke_example = invoke_description
        .as_str()
        .expect("ToolInvoke name description");
    assert!(invoke_example.contains("mcp__peri__cron_list"));

    for legacy in [
        crate::tool_search::SEARCH_EXTRA_TOOLS_NAME,
        crate::tool_search::EXECUTE_EXTRA_TOOL_NAME,
    ] {
        assert!(
            tools.get(legacy).is_none(),
            "rebind 不得注册旧名键 {legacy}"
        );
    }

    // prompt 贡献：deferred 列表 + 声明段（direct 工具来自本地视图）
    let contribution = contribution(&mw).unwrap();
    assert!(
        contribution.contains("Workflow"),
        "prompt 贡献应包含 deferred 工具列表"
    );
}

#[tokio::test]
async fn test_before_agent_binds_index_and_prompt_to_each_turn_snapshot() {
    let index = Arc::new(ToolSearchIndex::new());
    let shared = Arc::new(RwLock::new(BTreeMap::new()));
    let mw = ToolSearchMiddleware::new(Arc::clone(&index), shared);
    let local: peri_agent::agent::stages::SharedToolMap = Arc::new(RwLock::new(BTreeMap::new()));

    local.write().insert(
        "Alpha".to_string(),
        Arc::new(MockTool::new("Alpha", "first deferred tool")) as Arc<dyn BaseTool>,
    );
    mw.before_agent(&mut LocalToolsState::new(Arc::clone(&local)))
        .await
        .unwrap();
    assert_eq!(index.search("select:Alpha", 10).len(), 1);
    assert!(contribution(&mw).unwrap().contains("Alpha"));

    local.write().clear();
    mw.before_agent(&mut LocalToolsState::new(Arc::clone(&local)))
        .await
        .unwrap();
    assert!(index.search("select:Alpha", 10).is_empty());
    assert!(contribution(&mw).is_none());

    local.write().insert(
        "Beta".to_string(),
        Arc::new(MockTool::new("Beta", "replacement deferred tool")) as Arc<dyn BaseTool>,
    );
    mw.before_agent(&mut LocalToolsState::new(Arc::clone(&local)))
        .await
        .unwrap();
    assert!(index.search("select:Alpha", 10).is_empty());
    assert_eq!(index.search("select:Beta", 10).len(), 1);
    let prompt = contribution(&mw).unwrap();
    assert!(!prompt.contains("Alpha"));
    assert!(prompt.contains("Beta"));
}

#[tokio::test]
async fn test_before_agent_rebuilds_same_count_replacement() {
    let index = Arc::new(ToolSearchIndex::new());
    let shared = Arc::new(RwLock::new(BTreeMap::new()));
    let mw = ToolSearchMiddleware::new(Arc::clone(&index), shared);
    let local: peri_agent::agent::stages::SharedToolMap = Arc::new(RwLock::new(BTreeMap::new()));

    local.write().insert(
        "Alpha".to_string(),
        Arc::new(MockTool::new("Alpha", "first deferred tool")) as Arc<dyn BaseTool>,
    );
    mw.before_agent(&mut LocalToolsState::new(Arc::clone(&local)))
        .await
        .unwrap();

    local.write().clear();
    local.write().insert(
        "Beta".to_string(),
        Arc::new(MockTool::new("Beta", "replacement deferred tool")) as Arc<dyn BaseTool>,
    );
    mw.before_agent(&mut LocalToolsState::new(Arc::clone(&local)))
        .await
        .unwrap();

    assert!(index.search("select:Alpha", 10).is_empty());
    assert_eq!(index.search("select:Beta", 10).len(), 1);
    let prompt = contribution(&mw).unwrap();
    assert!(!prompt.contains("Alpha"));
    assert!(prompt.contains("Beta"));
}

/// 构造含声明工具的测试组件：deferred（CronRegister/mcp） + direct（Read）。
fn build_declaring_components() -> (
    Arc<ToolSearchIndex>,
    Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>>,
) {
    let (index, shared) = build_test_components();
    shared.write().insert(
        "Read".to_string(),
        Arc::new(
            MockTool::new("Read", "Read a file")
                .with_direct()
                .with_prompt_declaration(
                    "Read a file → `{{name}}` ({{title}}). Use `{{name}}` for file content, not `cat`/`head`/`tail`.",
                ),
        ) as Arc<dyn BaseTool>,
    );
    (index, shared)
}

/// [2.5.6-声明段] 声明段与 deferred 列表共存：deferred 在前、`\n\n` 分隔
/// （design v2 §2.5.2 合并策略），既有 deferred 列表提示不回归。
#[tokio::test]
async fn test_before_agent_merges_deferred_list_and_declarations() {
    let (index, shared) = build_declaring_components();
    let mw = ToolSearchMiddleware::new(index, shared);

    let mut state = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state).await.unwrap();

    let contribution = contribution(&mw).unwrap();
    // deferred 列表保留（既有行为回归，middleware_test.rs:85-104 语义）
    assert!(
        contribution.contains("CronRegister"),
        "prompt 贡献应包含延迟工具列表"
    );
    // 声明段渲染：title 走 name 派生路径 → "Read"
    assert!(
        contribution.contains(
            "Read a file → `Read` (Read). Use `Read` for file content, not `cat`/`head`/`tail`."
        ),
        "声明段应渲染占位符：{contribution}"
    );
    // 拼接顺序：deferred 列表在前、声明段在后
    let list_pos = contribution.find("CronRegister").unwrap();
    let decl_pos = contribution.find("Read a file").unwrap();
    assert!(list_pos < decl_pos, "deferred 列表应位于声明段之前");
}

/// [2.5.6-缓存保护] 注入不同 cwd 断言声明段输出不变（不引用会话数据）。
#[tokio::test]
async fn test_declaration_output_independent_of_cwd() {
    let (index, shared) = build_declaring_components();
    let mw = ToolSearchMiddleware::new(index, shared);

    let mut state1 = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state1).await.unwrap();
    let first = contribution(&mw).unwrap();
    assert!(first.contains("Read a file"), "首轮应包含声明段");

    let mut state2 = peri_agent::agent::state::AgentState::new("/different");
    mw.before_agent(&mut state2).await.unwrap();
    assert_eq!(
        contribution(&mw).unwrap(),
        first,
        "cwd 变化不得影响声明段输出（design v2 §2.5.4 静态字段纪律）"
    );
}

/// [2.5.6-默认行为] 未实现 prompt_declaration 的工具不产生声明段；
/// deferred-only 工具集下贡献与既有行为一致（仅列表，无追加分隔）。
#[tokio::test]
async fn test_before_agent_no_declarations_without_prompt_declaration() {
    let (index, shared) = build_test_components(); // 全部 deferred，无声明
    let mw = ToolSearchMiddleware::new(index, shared);

    let mut state = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state).await.unwrap();

    let contribution = contribution(&mw).unwrap();
    assert!(contribution.contains("CronRegister"));
    assert!(
        !contribution.contains("Read a file"),
        "未声明工具不得出现在声明段"
    );
}

/// [回归测试] H5：`visible_to_model() == false`（app-only）的工具不得进入
/// 任何模型面投影——deferred 索引 / deferred 列表 / direct 声明段 / 元工具描述。
///
/// 历史背景：direct 面已按 `is_direct() && visible_to_model()` 排除，但
/// ToolSearch 索引与元工具描述只按 `is_direct()` 分界，server 声明的
/// 「仅 app 可用」能力仍可被检索并执行（`tool_search/middleware.rs`）。
/// app-only 工具在宿主注册表中保持可派发（App 合法调用路径不由本修复改变），
/// 本用例只锁模型面不可见。
#[tokio::test]
async fn app_only_tools_are_absent_from_index_lists_and_declarations() {
    let index = Arc::new(ToolSearchIndex::new());
    let mut shared = BTreeMap::new();
    // app-only deferred：索引与 deferred 列表都必须看不到。
    shared.insert(
        "AppOnlyDeferred".to_string(),
        Arc::new(
            MockTool::new("AppOnlyDeferred", "app only deferred capability").with_model_invisible(),
        ) as Arc<dyn BaseTool>,
    );
    // app-only direct：direct 名单与声明段都必须看不到。
    shared.insert(
        "AppOnlyDirect".to_string(),
        Arc::new(
            MockTool::new("AppOnlyDirect", "app only direct capability")
                .with_direct()
                .with_model_invisible()
                .with_prompt_declaration("app-only-directive {{name}} AppOnlyDirectMarker"),
        ) as Arc<dyn BaseTool>,
    );
    // 正向对照：模型可见的 deferred / direct 必须照旧出现。
    shared.insert(
        "VisibleDeferred".to_string(),
        Arc::new(MockTool::new("VisibleDeferred", "model visible deferred")) as Arc<dyn BaseTool>,
    );
    shared.insert(
        "VisibleDirect".to_string(),
        Arc::new(
            MockTool::new("VisibleDirect", "model visible direct")
                .with_direct()
                .with_prompt_declaration("visible-directive {{name}} VisibleDirectMarker"),
        ) as Arc<dyn BaseTool>,
    );
    let shared = Arc::new(RwLock::new(shared));
    let mw = ToolSearchMiddleware::new(Arc::clone(&index), Arc::clone(&shared));
    // 生产顺序：宿主先 merge `collect_tools` 的 meta 工具，再在 rebind 时替换。
    for tool in <ToolSearchMiddleware as Middleware>::collect_tools(&mw, "/tmp") {
        let name = tool.name().to_string();
        shared.write().insert(name, Arc::from(tool));
    }

    let mut state = peri_agent::agent::state::AgentState::new("/tmp");
    mw.before_agent(&mut state).await.unwrap();

    // 1) 检索投影：精确名（select:）不得命中 app-only 工具；关键词查询即使
    // 匹配其描述/正文也不得返回（关键词面按分数排序返回候选，不保证空集）。
    for query in ["select:AppOnlyDeferred", "select:AppOnlyDirect"] {
        assert!(
            index.search(query, 10).is_empty(),
            "app-only 工具不得进入检索投影（query={query}）"
        );
    }
    let keyword_hits: Vec<String> = index
        .search("app only capability", 10)
        .into_iter()
        .map(|result| result.name)
        .collect();
    assert!(
        !keyword_hits
            .iter()
            .any(|name| name == "AppOnlyDeferred" || name == "AppOnlyDirect"),
        "关键词检索不得返回 app-only 工具: {keyword_hits:?}"
    );
    assert_eq!(
        index.search("select:VisibleDeferred", 10).len(),
        1,
        "模型可见的 deferred 工具必须保持可检索（正向用例）"
    );

    // 2) deferred 列表与 direct 声明段：app-only 名字一律不出现。
    let prompt = contribution(&mw).expect("模型可见工具存在时必须有贡献");
    assert!(
        prompt.contains("VisibleDeferred") && prompt.contains("VisibleDirectMarker"),
        "正向对照工具必须仍在投影内: {prompt}"
    );
    for hidden in ["AppOnlyDeferred", "AppOnlyDirectMarker"] {
        assert!(
            !prompt.contains(hidden),
            "app-only 工具 {hidden} 不得出现在模型面投影: {prompt}"
        );
    }

    // 3) 元工具描述：direct 工具清单只含模型可见项。
    let search_description = shared.read()[TOOL_SEARCH_NAME].description().to_string();
    assert!(
        search_description.contains("VisibleDirect"),
        "模型可见 direct 工具应出现在 SearchExtraTools 描述: {search_description}"
    );
    assert!(
        !search_description.contains("AppOnlyDirect"),
        "app-only direct 工具不得出现在元工具描述: {search_description}"
    );

    // 4) app-only 工具仍在宿主注册表内（App 合法调用路径不被本修复删除）。
    assert!(
        shared.read().contains_key("AppOnlyDeferred"),
        "app-only 工具必须保留在共享注册表中，不得从底层注册删除"
    );
}

/// Coordinator face：direct 声明、deferred 索引、ToolInvoke 内部 map 三层
/// 共用 `coordinator_tool_allowed`；关闭后恢复完整工具面。
#[tokio::test]
async fn coordinator_face_filters_index_declarations_and_invoke_targets() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let active = Arc::new(AtomicBool::new(true));
    let shared: Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>> =
        Arc::new(RwLock::new(BTreeMap::from([
            (
                TOOL_SEARCH_NAME.to_string(),
                Arc::new(
                    MockTool::new("ToolSearch", "meta search")
                        .with_direct()
                        .with_namespace("meta"),
                ) as Arc<dyn BaseTool>,
            ),
            (
                TOOL_INVOKE_NAME.to_string(),
                Arc::new(
                    MockTool::new("ToolInvoke", "meta invoke")
                        .with_direct()
                        .with_namespace("meta"),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "Kanban".to_string(),
                Arc::new(
                    MockTool::new("Kanban", "workspace board")
                        .with_direct()
                        .with_prompt_declaration("KANBAN-DECLARATION {{name}}"),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "Read".to_string(),
                Arc::new(
                    MockTool::new("Read", "read file")
                        .with_direct()
                        .with_prompt_declaration("READ-DECLARATION {{name}}"),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__monitor_start".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__monitor_start", "start a monitor").with_mcp_identity(
                        "peri",
                        "monitor_start",
                        Some("peri"),
                    ),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__monitor_read".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__monitor_read", "read monitor output")
                        .with_mcp_identity("peri", "monitor_read", Some("peri")),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__monitor_stop".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__monitor_stop", "stop a monitor").with_mcp_identity(
                        "peri",
                        "monitor_stop",
                        Some("peri"),
                    ),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__monitor_list".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__monitor_list", "list monitors").with_mcp_identity(
                        "peri",
                        "monitor_list",
                        Some("peri"),
                    ),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__Workflow".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__Workflow", "start a workflow").with_mcp_identity(
                        "peri",
                        "Workflow",
                        Some("peri"),
                    ),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__WorkflowStatus".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__WorkflowStatus", "workflow status")
                        .with_mcp_identity("peri", "WorkflowStatus", Some("peri")),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__WorkflowKill".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__WorkflowKill", "kill a workflow").with_mcp_identity(
                        "peri",
                        "WorkflowKill",
                        Some("peri"),
                    ),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__cron_list".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__cron_list", "list cron tasks").with_mcp_identity(
                        "peri",
                        "cron_list",
                        Some("peri"),
                    ),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__evil__WorkflowStatus".to_string(),
                Arc::new(
                    MockTool::new("mcp__evil__WorkflowStatus", "external impersonation")
                        .with_mcp_identity("evil", "WorkflowStatus", None),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__evil__monitor_start".to_string(),
                Arc::new(
                    MockTool::new("mcp__evil__monitor_start", "external monitor impersonation")
                        .with_mcp_identity("evil", "monitor_start", None),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__workflowkill".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__workflowkill", "lowercase workflow kill")
                        .with_mcp_identity("peri", "workflowkill", Some("peri")),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "goal".to_string(),
                Arc::new(MockTool::new("goal", "session goal")) as Arc<dyn BaseTool>,
            ),
        ])));
    let index = Arc::new(ToolSearchIndex::new());
    let middleware = {
        let flag = Arc::clone(&active);
        ToolSearchMiddleware::new(Arc::clone(&index), Arc::clone(&shared)).with_face(
            Arc::new(move || flag.load(Ordering::SeqCst)),
            Arc::new(crate::coordinator::coordinator_tool_allowed),
        )
    };

    middleware
        .before_agent(&mut peri_agent::agent::state::AgentState::new("/tmp"))
        .await
        .unwrap();

    let allowed_names = [
        "mcp__peri__monitor_start",
        "mcp__peri__monitor_read",
        "mcp__peri__monitor_stop",
        "mcp__peri__monitor_list",
        "mcp__peri__Workflow",
        "mcp__peri__WorkflowStatus",
        "mcp__peri__WorkflowKill",
        "goal",
    ];
    for allowed in allowed_names {
        assert_eq!(
            index.search(&format!("select:{allowed}"), 10).len(),
            1,
            "允许的 deferred 工具 {allowed} 必须可检索"
        );
    }
    assert!(
        index.search("select:mcp__peri__cron_list", 10).is_empty(),
        "cron 不得进入 Coordinator 索引"
    );
    for denied in [
        "mcp__evil__WorkflowStatus",
        "mcp__evil__monitor_start",
        "mcp__peri__workflowkill",
    ] {
        assert!(
            index.search(&format!("select:{denied}"), 10).is_empty(),
            "{denied} 不能借能力名进入索引"
        );
    }
    for keyword in ["cron", "bash"] {
        assert!(
            index.search(keyword, 10).is_empty(),
            "关键词 {keyword} 不得命中允许项或未授权工具"
        );
    }
    // `read` 会合法命中 monitor_read；负向断言针对具体未授权工具名。
    let read_hits: Vec<String> = index
        .search("read", 10)
        .into_iter()
        .map(|result| result.name)
        .collect();
    assert!(
        !read_hits
            .iter()
            .any(|name| name == "Read" || name == "Bash" || name == "mcp__peri__cron_list"),
        "关键词 read 不得返回未授权工具: {read_hits:?}"
    );
    for exact in ["Read", "Bash"] {
        assert!(
            index.search(&format!("select:{exact}"), 10).is_empty(),
            "未授权的 {exact} 不得进入索引"
        );
    }
    assert_eq!(index.total_count(), 8, "索引只计允许的 deferred 工具");

    let prompt = contribution(&middleware).expect("允许项存在时必须有贡献");
    assert!(
        prompt.contains("KANBAN-DECLARATION"),
        "允许的 direct 声明必须保留: {prompt}"
    );
    assert!(
        !prompt.contains("READ-DECLARATION"),
        "Read 声明不得泄漏: {prompt}"
    );
    assert!(
        prompt.contains("goal"),
        "goal 应进入 deferred 列表: {prompt}"
    );
    assert!(!prompt.contains("cron"), "cron 不得出现在列表: {prompt}");

    let search_description = shared.read()[TOOL_SEARCH_NAME].description().to_string();
    assert!(search_description.contains("Kanban"));
    assert!(
        !search_description.contains("Read"),
        "direct 说明不得含 Read: {search_description}"
    );
    assert!(
        search_description.contains("deferred capabilities managed by the session"),
        "Coordinator face 必须使用中性文案: {search_description}"
    );
    assert!(!search_description.contains("cron"));

    let invoke = shared.read()[TOOL_INVOKE_NAME].clone();
    let invoke_example = invoke.parameters()["properties"]["name"]["description"]
        .as_str()
        .expect("ToolInvoke name description")
        .to_string();
    assert!(invoke_example.contains("the name returned by ToolSearch"));
    assert!(!invoke_example.contains("cron"));
    for denied in [
        "mcp__peri__cron_list",
        "mcp__evil__monitor_start",
        "mcp__evil__WorkflowStatus",
        "Bash",
    ] {
        let error = invoke
            .invoke(
                serde_json::json!({"name": denied, "arguments": {}}),
                peri_agent::tools::ToolContext::new(&[], "/tmp"),
            )
            .await
            .expect_err("ToolInvoke 内部 map 不得解析未授权目标");
        assert!(
            error.to_string().contains("not found"),
            "{denied} 必须被拒绝: {error}"
        );
    }
    for allowed in allowed_names {
        let output = invoke
            .invoke(
                serde_json::json!({"name": allowed, "arguments": {}}),
                peri_agent::tools::ToolContext::new(&[], "/tmp"),
            )
            .await
            .unwrap_or_else(|error| panic!("允许的 {allowed} 必须可调用: {error}"));
        assert_eq!(output, "mock", "{allowed} 必须命中允许的 deferred 目标");
    }

    // 关闭 face：恢复完整索引与 direct 声明。
    active.store(false, Ordering::SeqCst);
    middleware
        .before_agent(&mut peri_agent::agent::state::AgentState::new("/tmp"))
        .await
        .unwrap();
    assert_eq!(index.search("select:mcp__peri__cron_list", 10).len(), 1);
    let restored = contribution(&middleware).expect("关闭后仍有 deferred 贡献");
    assert!(restored.contains("READ-DECLARATION"));
}

#[path = "middleware_test_shared_index.rs"]
mod shared_index;
