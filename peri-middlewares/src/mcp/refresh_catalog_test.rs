//! Task 5 跨模块回归：Reason 边界发布、ToolSearch 重绑与旧工具移除。
//!
//! 使用真实本地 MCP server 与 `McpClientPool::refresh_server_from_disk` 驱动
//! `SessionToolCatalog` / `ToolSearchMiddleware` / `ToolInvoke`，证明刷新只推进
//! generation：当前 Act 的固定视图不变，下一 Reason 边界才发布新目录并重绑
//! ToolSearch，旧工具在 refreshed catalog 与 ToolSearch 中消失。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(unix)]
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use peri_acp_types::mcp_control::SessionMcpCatalogPort;
use peri_acp_types::meta_harness::{AssemblyPlan, ChainSlot, ExecutionProfile};
use peri_agent::agent::stages::SharedToolMap;
#[cfg(unix)]
use peri_agent::middleware::capabilities::CatalogState;
use peri_agent::middleware::r#trait::Middleware;
#[cfg(unix)]
use peri_agent::session::tool_catalog::ToolSource;
use peri_agent::session::tool_catalog::{SessionToolCatalog, ToolFilterPolicy};
use peri_agent::tools::BaseTool;
#[cfg(unix)]
use peri_agent::tools::ToolContext;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::config::McpCachePolicy;
use super::discover_tool::DiscoverMCPTool;
#[cfg(unix)]
use super::refresh::McpRefreshStatus;
use super::refresh::{McpRefreshError, McpRefreshOutcome};
use super::{McpClientPool, McpInitStatus, McpTaskOwner, McpTaskShutdownReport};
use crate::tool_search::{
    ToolSearchIndex, ToolSearchMiddleware, TOOL_INVOKE_NAME, TOOL_SEARCH_NAME,
};

const FIXTURE_SCRIPT: &str = r#"
import json, os, sys
tool = os.environ.get("FIXTURE_TOOL", "echo")
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req: continue
    method = req.get("method")
    if method == "initialize":
        result = {"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{}},"serverInfo":{"name":"refresh-catalog-fixture","version":"1"}}
    elif method == "tools/list":
        result = {"tools":[{"name":tool,"description":"fixture","inputSchema":{"type":"object","properties":{}}}]}
    elif method == "tools/call":
        result = {"content":[{"type":"text","text":str(os.getpid())}],"isError":False}
    elif method == "resources/list": result = {"resources":[]}
    elif method == "resources/templates/list": result = {"resourceTemplates":[]}
    elif method == "ping": result = {}
    else:
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32601,"message":"Method not found"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":result}), flush=True)
"#;

const SERVER: &str = "docs";
const SESSION: &str = "s1";

fn python_command() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn server_entry(tool: &str) -> Value {
    json!({
        "command": python_command(),
        "args": ["-u", "-c", FIXTURE_SCRIPT],
        "env": {"FIXTURE_TOOL": tool}
    })
}

fn effective_tool_name(tool: &str) -> String {
    format!("mcp__{SERVER}__{tool}")
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(unix)]
fn assert_process_gone(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if !process_alive(pid) {
            return;
        }
        assert!(Instant::now() < deadline, "process {pid} must have exited");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct CatalogFixture {
    _dir: tempfile::TempDir,
    cwd: PathBuf,
    owner: McpTaskOwner,
    pool: Arc<McpClientPool>,
}

impl CatalogFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let global_settings = dir.path().join("global").join("settings.json");
        let (owner, spawner) = McpTaskOwner::new();
        let mut pool = McpClientPool::new_empty_with_cache_policy(McpCachePolicy::Disabled);
        pool.task_spawner = spawner;
        pool.bind_execution_cwd(&cwd).unwrap();
        let scope = peri_config::ConfigurationScope::try_new(cwd.clone(), global_settings).unwrap();
        let snapshot = Arc::new(
            peri_config::ConfigurationSnapshot::resolve(
                scope,
                peri_config::ConfigurationInputs::default(),
            )
            .unwrap(),
        );
        pool.set_configuration_snapshot(snapshot).unwrap();
        *pool.init_status.write() = McpInitStatus::Ready { total: 0 };
        // 真实 MCP bridge 调用会为当前会话登记外部任务执行；夹具绑定真实 TaskManager。
        let manager: Arc<dyn peri_acp_types::tasks::TaskManager> =
            Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
        pool.bind_session_task_manager(SESSION, &manager);
        Self {
            _dir: dir,
            cwd,
            owner,
            pool: Arc::new(pool),
        }
    }

    fn write_project(&self, tool: &str) {
        write_json(
            &self.cwd.join(".mcp.json"),
            &json!({"mcpServers": {SERVER: server_entry(tool)}}),
        );
    }

    fn catalog_source(&self) -> Arc<dyn SessionMcpCatalogPort> {
        crate::mcp::control::catalog_source(Arc::clone(&self.pool), SESSION, None)
    }

    async fn refresh_server(&self) -> Result<McpRefreshOutcome, McpRefreshError> {
        self.pool
            .refresh_server_from_disk(SESSION, SERVER, &CancellationToken::new())
            .await
    }

    async fn cleanup(mut self) {
        self.pool.begin_shutdown();
        assert_eq!(self.owner.shutdown().await, McpTaskShutdownReport::Complete);
        assert!(self.pool.shutdown().await.is_complete());
    }
}

#[cfg(unix)]
struct LocalCatalogState {
    tools: SharedToolMap,
    recalls: Vec<String>,
}

#[cfg(unix)]
impl LocalCatalogState {
    fn new(tools: SharedToolMap) -> Self {
        Self {
            tools,
            recalls: Vec::new(),
        }
    }
}

#[cfg(unix)]
impl CatalogState for LocalCatalogState {
    fn local_tools(&self) -> Option<&SharedToolMap> {
        Some(&self.tools)
    }

    fn push_recall(&mut self, item: String) {
        self.recalls.push(item);
    }
}

fn build_tool_search_middleware() -> ToolSearchMiddleware {
    let shared: SharedToolMap = Arc::new(RwLock::new(BTreeMap::new()));
    ToolSearchMiddleware::new(Arc::new(ToolSearchIndex::new()), shared)
}

fn tool_search_base_tools(
    middleware: &ToolSearchMiddleware,
    cwd: &str,
) -> BTreeMap<String, Arc<dyn BaseTool>> {
    <ToolSearchMiddleware as Middleware>::collect_tools(middleware, cwd)
        .into_iter()
        .map(|tool| {
            (
                tool.name().to_string(),
                Arc::from(tool) as Arc<dyn BaseTool>,
            )
        })
        .collect()
}

fn discover_tool(pool: Arc<McpClientPool>) -> Arc<dyn BaseTool> {
    Arc::new(DiscoverMCPTool::new(pool, None).with_session_id(SESSION)) as Arc<dyn BaseTool>
}

#[cfg(unix)]
fn tool_context<'a>(
    messages: &'a [peri_agent::messages::BaseMessage],
    cwd: &'a str,
) -> ToolContext<'a> {
    ToolContext::new(messages, cwd).with_session_identity(SESSION, "turn-1")
}

#[cfg(unix)]
async fn search_names(tool: &Arc<dyn BaseTool>, query: &str) -> Vec<String> {
    let messages = Vec::new();
    let output = tool
        .invoke(json!({"query": query}), tool_context(&messages, "/tmp"))
        .await
        .expect("ToolSearch query must execute");
    let value: Value = serde_json::from_str(&output).expect("ToolSearch output must be JSON");
    value["results"]
        .as_array()
        .expect("results must be an array")
        .iter()
        .filter_map(|result| result["name"].as_str().map(str::to_string))
        .collect()
}

#[cfg(unix)]
async fn invoke_target(
    tool: &Arc<dyn BaseTool>,
    target: &str,
    cwd: &str,
) -> Result<String, String> {
    let messages = Vec::new();
    tool.invoke(
        json!({"name": target, "arguments": {}}),
        tool_context(&messages, cwd),
    )
    .await
    .map_err(|error| error.to_string())
}

#[cfg(unix)]
#[tokio::test]
async fn refresh_publishes_only_at_next_reason_and_rebinds_tool_search() {
    let fixture = CatalogFixture::new();
    fixture.write_project("old_tool");
    let started = fixture
        .refresh_server()
        .await
        .expect("initial refresh must start the old tool server");
    assert_eq!(started.server, SERVER);
    assert_eq!(started.status, McpRefreshStatus::Connected);
    assert_eq!(started.source, "project");
    let cwd = fixture.cwd.clone();
    let cwd = cwd.to_str().unwrap();

    let middleware = build_tool_search_middleware();
    let mut base = tool_search_base_tools(&middleware, cwd);
    base.insert(
        "DiscoverMCP".to_string(),
        discover_tool(Arc::clone(&fixture.pool)),
    );
    let catalog = Arc::new(
        SessionToolCatalog::try_new(base, Some(fixture.catalog_source()))
            .expect("base tool catalog must not contain conflicting aliases"),
    );

    let initial = catalog.snapshot();
    let initial_generation = initial.generation;
    let old_effective = effective_tool_name("old_tool");
    let new_effective = effective_tool_name("new_tool");
    assert!(initial.tools.contains_key(&old_effective));
    assert!(!initial.tools.contains_key(&new_effective));
    let initial_discover = initial
        .tools
        .get("DiscoverMCP")
        .expect("DiscoverMCP must be provided as base/meta tool");
    assert!(!initial_discover.tool.is_direct());
    assert_eq!(initial_discover.tool.namespace(), Some("meta"));
    assert_eq!(initial_discover.source, ToolSource::CoreOrMiddleware);
    assert!(initial
        .direct_definitions
        .iter()
        .all(|definition| definition.name != "DiscoverMCP" && definition.name != old_effective));

    // 首个 Reason 边界：refresh（同代次不重发布）→ working map swap → before_reason_catalog → pin。
    let unchanged = catalog
        .refresh()
        .expect("same generation refresh must not republish");
    assert!(Arc::ptr_eq(&initial, &unchanged));
    let working: SharedToolMap = Arc::new(RwLock::new(initial.tool_map()));
    let mut state = LocalCatalogState::new(Arc::clone(&working));
    Middleware::before_reason_catalog(&middleware, &mut state)
        .await
        .expect("initial ToolSearch rebind must succeed");
    let initial_search = Arc::clone(&working.read()[TOOL_SEARCH_NAME]);
    assert_eq!(
        search_names(&initial_search, &format!("select:{old_effective}")).await,
        vec![old_effective.clone()]
    );
    let act_view = catalog
        .pin_working_tools(&working.read())
        .expect("current act view must pin");
    assert_eq!(act_view.generation, initial_generation);
    assert!(Arc::ptr_eq(
        &act_view.tools[&old_effective].tool,
        &initial.tools[&old_effective].tool
    ));
    let initial_invoke = Arc::clone(&working.read()[TOOL_INVOKE_NAME]);
    let old_pid = invoke_target(&initial_invoke, &old_effective, cwd)
        .await
        .expect("old tool must be invocable before refresh");
    let old_pid: u32 = old_pid.trim().parse().expect("fixture returns pid");
    assert!(process_alive(old_pid));

    // 修改工作区 .mcp.json 并刷新：只推进 pool generation，不改变已发布/在途视图。
    fixture.write_project("new_tool");
    let outcome = fixture
        .refresh_server()
        .await
        .expect("refresh must replace server with latest disk config");
    assert_eq!(outcome.server, SERVER);
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    assert_eq!(outcome.source, "project");
    assert!(outcome.generation > initial_generation);
    assert_process_gone(old_pid);

    assert!(
        Arc::ptr_eq(&initial, &catalog.snapshot()),
        "published snapshot must remain the old object until Reason refresh"
    );
    assert_eq!(catalog.snapshot().generation, initial_generation);
    assert!(catalog.snapshot().tools.contains_key(&old_effective));
    assert!(!catalog.snapshot().tools.contains_key(&new_effective));
    assert!(
        Arc::ptr_eq(
            &act_view.tools[&old_effective].tool,
            &initial.tools[&old_effective].tool
        ),
        "pinned act view must keep the old tool object"
    );
    assert!(!act_view.tools.contains_key(&new_effective));
    {
        let working_guard = working.read();
        assert!(working_guard.contains_key(&old_effective));
        assert!(
            !working_guard.contains_key(&new_effective),
            "current act working map must not switch mid-act"
        );
        assert!(Arc::ptr_eq(
            &working_guard[&old_effective],
            &act_view.tools[&old_effective].tool
        ));
    }

    // 下一 Reason：catalog.refresh() 发布新目录并重绑 ToolSearch。
    let next = catalog.refresh().expect("next Reason refresh must publish");
    assert_eq!(next.generation, outcome.generation);
    assert!(next.generation > initial_generation);
    assert!(!next.tools.contains_key(&old_effective));
    assert!(next.tools.contains_key(&new_effective));
    assert_eq!(
        next.tools[&new_effective].source,
        ToolSource::Mcp(SERVER.to_string())
    );
    let next_discover = next
        .tools
        .get("DiscoverMCP")
        .expect("DiscoverMCP must remain in catalog after refresh");
    assert!(
        !next_discover.tool.is_direct(),
        "DiscoverMCP must stay deferred after refresh"
    );
    assert_eq!(next_discover.tool.namespace(), Some("meta"));
    assert!(next
        .direct_definitions
        .iter()
        .all(|definition| definition.name != "DiscoverMCP" && definition.name != new_effective));

    *working.write() = next.tool_map();
    let mut state = LocalCatalogState::new(Arc::clone(&working));
    Middleware::before_reason_catalog(&middleware, &mut state)
        .await
        .expect("next Reason ToolSearch rebind must succeed");

    let tools_after = working.read().clone();
    let search = Arc::clone(&tools_after[TOOL_SEARCH_NAME]);
    assert_eq!(
        search_names(&search, &format!("select:{new_effective}")).await,
        vec![new_effective.clone()]
    );
    assert!(
        search_names(&search, &format!("select:{old_effective}"))
            .await
            .is_empty(),
        "old tool must disappear from rebound ToolSearch index"
    );
    assert_eq!(
        search_names(&search, "select:DiscoverMCP").await,
        vec!["DiscoverMCP".to_string()]
    );
    let keyword = search_names(&search, "new_tool").await;
    assert!(
        keyword.iter().any(|name| name == &new_effective),
        "keyword search must discover the new tool: {keyword:?}"
    );

    let invoke = Arc::clone(&tools_after[TOOL_INVOKE_NAME]);
    let old_error = invoke_target(&invoke, &old_effective, cwd)
        .await
        .expect_err("old tool must no longer bind after next Reason");
    assert!(
        old_error.contains("Tool not found") && old_error.contains(&old_effective),
        "unexpected old target error: {old_error}"
    );
    let new_pid = invoke_target(&invoke, &new_effective, cwd)
        .await
        .expect("new tool must be invocable through ToolInvoke");
    let new_pid: u32 = new_pid.trim().parse().expect("fixture returns pid");
    assert!(process_alive(new_pid));
    assert_ne!(new_pid, old_pid);

    // 在途 Act 的固定视图不随后续发布和重绑改变。
    assert!(Arc::ptr_eq(
        &act_view.tools[&old_effective].tool,
        &initial.tools[&old_effective].tool
    ));
    assert!(!act_view.tools.contains_key(&new_effective));

    fixture.cleanup().await;
}

#[tokio::test]
async fn mcp_closed_candidates_do_not_enter_catalog() {
    let fixture = CatalogFixture::new();
    fixture.write_project("old_tool");
    let started = fixture
        .refresh_server()
        .await
        .expect("initial refresh must start the old tool server");
    let cwd = fixture.cwd.clone();
    let cwd = cwd.to_str().unwrap();

    let disabled: HashSet<String> = [ChainSlot::Mcp.name().to_string()].into_iter().collect();
    let plan = AssemblyPlan::new(&disabled, ExecutionProfile::Main);
    assert!(
        !plan.contains(ChainSlot::Mcp),
        "McpMiddleware closure must disable the Mcp chain slot"
    );

    // 生产装配在 Mcp 槽位关闭时不构造 McpMiddleware（无 DiscoverMCP），
    // 也不向目录绑定 MCP 来源端口。
    let middleware = build_tool_search_middleware();
    let base = tool_search_base_tools(&middleware, cwd);
    assert!(!base.contains_key("DiscoverMCP"));
    let catalog = SessionToolCatalog::try_with_filter(
        base,
        plan.contains(ChainSlot::Mcp)
            .then_some(fixture.catalog_source()),
        ToolFilterPolicy::canonical(None, vec![]),
    )
    .expect("closed Mcp catalog must build");
    let closed_snapshot = catalog.snapshot();
    assert_eq!(closed_snapshot.generation, 0);
    assert!(closed_snapshot.tools.contains_key(TOOL_SEARCH_NAME));
    assert!(!closed_snapshot.tools.contains_key("DiscoverMCP"));
    assert!(closed_snapshot
        .tools
        .values()
        .all(|entry| entry.tool.mcp_server_name().is_none()));

    // 关闭状态下刷新磁盘配置也不得让 MCP 候选进入目录。
    fixture.write_project("new_tool");
    let outcome = fixture
        .refresh_server()
        .await
        .expect("refresh under closed Mcp must still replace the pool instance");
    assert!(outcome.generation > started.generation);
    let refreshed = catalog
        .refresh()
        .expect("closed Mcp catalog refresh must stay constructible");
    assert!(
        Arc::ptr_eq(&closed_snapshot, &refreshed),
        "closed Mcp catalog must not publish a new generation"
    );
    assert_eq!(refreshed.generation, 0);
    assert!(!refreshed
        .tools
        .contains_key(&effective_tool_name("old_tool")));
    assert!(!refreshed
        .tools
        .contains_key(&effective_tool_name("new_tool")));
    assert!(refreshed
        .tools
        .values()
        .all(|entry| entry.tool.mcp_server_name().is_none()));

    fixture.cleanup().await;
}

#[tokio::test]
async fn tool_search_closed_keeps_discover_mcp_out_of_direct_tools() {
    let fixture = CatalogFixture::new();
    fixture.write_project("old_tool");
    fixture
        .refresh_server()
        .await
        .expect("initial refresh must start the old tool server");
    let cwd = fixture.cwd.clone();
    let cwd = cwd.to_str().unwrap();

    let disabled: HashSet<String> = [ChainSlot::ToolSearch.name().to_string()]
        .into_iter()
        .collect();
    let plan = AssemblyPlan::new(&disabled, ExecutionProfile::Main);
    assert!(
        !plan.contains(ChainSlot::ToolSearch),
        "ToolSearch closure must disable the ToolSearch chain slot"
    );

    // Mcp 槽位仍开启：DiscoverMCP 作为 deferred base/meta 工具存在；
    // ToolSearch 槽位关闭时生产链不收集 ToolSearch/ToolInvoke。
    let middleware = build_tool_search_middleware();
    let mut base = BTreeMap::new();
    if plan.contains(ChainSlot::ToolSearch) {
        base.extend(tool_search_base_tools(&middleware, cwd));
    }
    assert!(!base.contains_key(TOOL_SEARCH_NAME));
    assert!(!base.contains_key(TOOL_INVOKE_NAME));
    base.insert(
        "DiscoverMCP".to_string(),
        discover_tool(Arc::clone(&fixture.pool)),
    );
    let catalog = SessionToolCatalog::try_new(base, Some(fixture.catalog_source()))
        .expect("closed ToolSearch catalog must build");

    let snapshot = catalog.snapshot();
    let discover = snapshot
        .tools
        .get("DiscoverMCP")
        .expect("McpMiddleware supplies DiscoverMCP");
    assert!(
        !discover.tool.is_direct(),
        "DiscoverMCP must remain deferred"
    );
    assert_eq!(discover.tool.namespace(), Some("meta"));
    assert!(discover.tool.visible_to_model());
    assert!(
        snapshot
            .direct_definitions
            .iter()
            .all(|definition| definition.name != "DiscoverMCP"),
        "deferred DiscoverMCP must not appear as a direct tool: {:?}",
        snapshot.direct_definitions
    );
    assert!(
        snapshot.direct_definitions.is_empty(),
        "without ToolSearch no meta or MCP tool is direct: {:?}",
        snapshot.direct_definitions
    );
    assert!(!snapshot.tools.contains_key(TOOL_SEARCH_NAME));
    assert!(!snapshot.tools.contains_key(TOOL_INVOKE_NAME));

    // 下一 Reason 刷新后同一口径仍成立：deferred DiscoverMCP 不会因刷新变成 direct。
    fixture.write_project("new_tool");
    fixture
        .refresh_server()
        .await
        .expect("refresh under closed ToolSearch");
    let refreshed = catalog
        .refresh()
        .expect("closed ToolSearch refresh must publish the next reason catalog");
    let discover = refreshed
        .tools
        .get("DiscoverMCP")
        .expect("DiscoverMCP must remain after refresh");
    assert!(!discover.tool.is_direct());
    assert_eq!(discover.tool.namespace(), Some("meta"));
    assert!(refreshed
        .direct_definitions
        .iter()
        .all(|definition| definition.name != "DiscoverMCP"));
    assert!(refreshed.direct_definitions.is_empty());
    assert!(!refreshed
        .tools
        .contains_key(&effective_tool_name("old_tool")));
    assert!(refreshed
        .tools
        .contains_key(&effective_tool_name("new_tool")));

    fixture.cleanup().await;
}
