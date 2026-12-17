//! DiscoverMCPTool 测试：deferred/meta 元数据、search/list/detail 语义、
//! JSON-RPC 错误契约、只读断言（空 services 池 + 空 registry 不 panic）。

use std::path::PathBuf;
use std::sync::Arc;

use peri_acp_types::mcp_skills;
use peri_acp_types::mcp_skills::HandleToken;
use peri_acp_types::mcp_skills::McpSkillRegistry;
use peri_acp_types::skills::SkillMetadata;
use peri_acp_types::skills::SkillOrigin;
use peri_acp_types::skills::SkillSource;
use peri_agent::tools::{BaseTool, ToolContext};
use rmcp::model::{Resource, Tool};
use serde_json::{json, Value};

use super::async_trait;
use super::ClientStatus;
use super::ConfigSource;
use super::DiscoverMCPTool;
use super::McpClientPool;
use super::RwLock;
use super::SharedToolMap;
use crate::mcp::client::{McpClientHandle, OAuthStatus};

fn schema() -> serde_json::Map<String, Value> {
    json!({
        "type": "object",
        "properties": { "text": { "type": "string" } },
        "required": ["text"]
    })
    .as_object()
    .unwrap()
    .clone()
}

fn make_tool(name: &str, description: &str) -> Tool {
    Tool::new(name.to_string(), description.to_string(), schema())
}

fn make_handle(name: &str, tools: Vec<Tool>, resources: Vec<Resource>) -> Arc<McpClientHandle> {
    Arc::new(McpClientHandle {
        call_gate: Default::default(),
        name: name.to_string(),
        version: None,
        connected_at: None,
        protocol_version: None,
        cache_version: None,
        peer: None,
        tools,
        resources,
        status: ClientStatus::Connected,
        oauth_status: OAuthStatus::Authorized,
        source: Some(ConfigSource::Project(PathBuf::from("/tmp/.mcp.json"))),
        url: Some(format!("https://{name}.example.com/mcp")),
        skills_capable: false,
    })
}

fn insert_handle(pool: &McpClientPool, handle: Arc<McpClientHandle>) {
    pool.clients.write().insert(handle.name.clone(), handle);
}

fn make_tool_box(registry: Option<Arc<McpSkillRegistry>>) -> DiscoverMCPTool {
    DiscoverMCPTool::new(Arc::new(McpClientPool::new_empty()), registry)
}

fn make_registry_with_skills() -> Arc<McpSkillRegistry> {
    let reg = Arc::new(McpSkillRegistry::new());
    let h: HandleToken = Arc::new(1u32);
    let skill = SkillMetadata {
        name: mcp_skills::mcp_skill_name("zzsrv", "zzskill"),
        aliases: Vec::new(),
        description: "A zz skill for zz query".to_string(),
        source: SkillSource::Mcp,
        origin: Some(SkillOrigin::Mcp {
            server: "zzsrv".to_string(),
            uri: "skill://zzskill/SKILL.md".to_string(),
        }),
        ..SkillMetadata::default()
    };
    reg.mark_discovery_started("zzsrv", h.clone());
    reg.mark_discovery_completed("zzsrv", h, vec![skill]);
    reg
}

async fn invoke(tool: &DiscoverMCPTool, method: &str, params: Value) -> Value {
    let out = tool
        .invoke(
            json!({ "method": method, "params": params }),
            ToolContext::new(&[], "/tmp"),
        )
        .await
        .expect("invoke 恒 Ok");
    serde_json::from_str(&out).expect("invoke 输出应为合法 JSON")
}

// ─── 元数据：deferred / meta / schema ──────────────────────────────────────

#[test]
fn tool_metadata_is_deferred_meta() {
    let tool = make_tool_box(None);
    assert_eq!(tool.name(), "DiscoverMCP");
    assert!(!tool.is_direct(), "不覆写 is_direct → deferred");
    assert_eq!(tool.namespace(), Some("meta"));
    let params = tool.parameters();
    assert_eq!(params["type"], "object");
    let branches = params["oneOf"].as_array().unwrap();
    assert_eq!(branches.len(), 3);
    {
        let paired_branches = branches.iter().zip([
            ("search", "query"),
            ("list", "server"),
            ("detail", "server"),
        ]);
        for (branch, (method, required)) in paired_branches {
            assert_eq!(branch["properties"]["method"]["enum"], json!([method]));
            assert_eq!(branch["required"], json!(["method", "params"]));
            assert_eq!(branch["additionalProperties"], false);
            let nested = &branch["properties"]["params"];
            assert_eq!(nested["required"], json!([required]));
            assert_eq!(nested["additionalProperties"], false);
        }
    }
    assert_eq!(
        branches[0]["properties"]["params"]["properties"]["max_results"],
        json!({"type": "integer", "minimum": 0, "maximum": 20, "default": 5})
    );
    assert_eq!(
        branches[1]["properties"]["params"]["properties"]["domain"]["enum"],
        json!(["tools", "resources", "skills", "agents"])
    );
    for field in [
        "execution_name",
        "original_name",
        "server",
        "direct",
        "agents",
    ] {
        assert!(tool.description().contains(field));
    }
    assert!(!tool.description().contains("三域"));
}

struct CatalogTool {
    name: &'static str,
    original: &'static str,
    direct: bool,
    visible: bool,
}

#[async_trait]
impl BaseTool for CatalogTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "目录专属描述"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    fn mcp_server_name(&self) -> Option<&str> {
        Some("plugin:foo.bar")
    }
    fn mcp_tool_name(&self) -> Option<&str> {
        Some(self.original)
    }
    fn is_direct(&self) -> bool {
        self.direct
    }
    fn visible_to_model(&self) -> bool {
        self.visible
    }
    async fn invoke(
        &self,
        _: Value,
        _: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        panic!("发现不得执行目标工具")
    }
}

fn make_catalog() -> SharedToolMap {
    let entries = [
        CatalogTool {
            name: "Read",
            original: "Read",
            direct: true,
            visible: true,
        },
        CatalogTool {
            name: "mcp__plugin_foo_bar__action",
            original: "action",
            direct: false,
            visible: true,
        },
        CatalogTool {
            name: "WorkflowAgentResult",
            original: "WorkflowAgentResult",
            direct: false,
            visible: false,
        },
    ];
    Arc::new(RwLock::new(
        entries
            .into_iter()
            .map(|tool| (tool.name.to_string(), Arc::new(tool) as Arc<dyn BaseTool>))
            .collect(),
    ))
}

fn make_catalog_pool() -> Arc<McpClientPool> {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(
        &pool,
        make_handle(
            "plugin:foo.bar",
            vec![
                make_tool("action", "目录专属描述"),
                make_tool("WorkflowAgentResult", "目录专属描述"),
                make_tool("removed", "目录专属描述"),
            ],
            vec![],
        ),
    );
    pool
}

/// [回归测试] 原始 pool 名称不能代替执行目录，隐藏和已撤下工具不得泄漏。
#[tokio::test]
async fn test_search_catalog_entries_resolve_and_list_uses_execution_names() {
    let catalog = make_catalog();
    let slot = Arc::new(RwLock::new(Some(catalog.clone())));
    let tool = DiscoverMCPTool::new(make_catalog_pool(), None).with_catalog_slot(&slot);
    assert_eq!(
        Arc::strong_count(&slot),
        1,
        "工具不得强持槽而形成目录引用环"
    );
    let result = invoke(&tool, "search", json!({"query": "目录专属描述"})).await;
    let entries = result.as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for entry in entries {
        let name = entry["execution_name"].as_str().unwrap();
        let target = peri_agent::tools::DirectToolInvocationResolver
            .resolve_model_target(name, &catalog.read())
            .unwrap();
        assert_eq!(entry["original_name"], target.mcp_tool_name().unwrap());
        assert_eq!(entry["server"], "plugin:foo.bar");
        assert_eq!(entry["direct"], target.is_direct());
        assert!(target.visible_to_model());
        assert!(entry["tool"]["inputSchema"].is_object());
    }
    let deferred = entries
        .iter()
        .find(|entry| entry["direct"] == false)
        .unwrap();
    assert_eq!(deferred["execution_name"], "mcp__plugin_foo_bar__action");
    assert_eq!(
        deferred["tool"],
        serde_json::to_value(make_tool("action", "目录专属描述")).unwrap()
    );
    let listed = invoke(
        &tool,
        "list",
        json!({"server": "plugin:foo.bar", "domain": "tools"}),
    )
    .await;
    assert_eq!(listed, result);
    let summary = invoke(&tool, "list", json!({"server": "plugin:foo.bar"})).await;
    assert_eq!(summary["tools"], listed);
    for query in ["mcp__plugin_foo_bar__action", "action"] {
        assert_eq!(
            invoke(&tool, "search", json!({"query": query})).await,
            json!([deferred])
        );
    }
}

#[tokio::test]
async fn test_no_catalog_slot_retains_raw_diagnostic_snapshot() {
    let pool = make_catalog_pool();
    let tool = DiscoverMCPTool::new(pool, None);
    assert_eq!(
        invoke(
            &tool,
            "list",
            json!({"server": "plugin:foo.bar", "domain": "tools"})
        )
        .await,
        json!(["action", "WorkflowAgentResult", "removed"])
    );
    assert_eq!(
        invoke(&tool, "search", json!({"query": "action"})).await,
        json!([{"type": "tool", "server": "plugin:foo.bar", "tool": make_tool("action", "目录专属描述")} ])
    );
}

/// 无目录槽的诊断回退也必须服从会话白名单：被排除的工具名不得经
/// `mcp/search` / `mcp/list` 泄露给模型。
#[tokio::test]
async fn test_no_catalog_slot_fallback_respects_the_session_allowlist() {
    let pool = make_catalog_pool();
    let mut config: peri_acp_types::plugin::McpServerConfig =
        serde_json::from_value(json!({"url": "https://plugin.test/mcp"})).expect("config");
    config.allowed_tools =
        peri_acp_types::mcp_tool_policy::ToolAllowlist::parse(&json!(["action"]))
            .expect("parse")
            .map(Arc::new);
    pool.configs
        .write()
        .insert("plugin:foo.bar".to_string(), config);
    let tool = DiscoverMCPTool::new(pool, None);

    assert_eq!(
        invoke(
            &tool,
            "list",
            json!({"server": "plugin:foo.bar", "domain": "tools"})
        )
        .await,
        json!(["action"]),
        "diagnostic fallback must not list excluded tool names"
    );
    assert_eq!(
        invoke(&tool, "search", json!({"query": "removed"})).await,
        json!([]),
        "search fallback must not match excluded tool names"
    );
    assert_eq!(
        invoke(&tool, "search", json!({"query": "目录专属描述"})).await,
        json!([{"type": "tool", "server": "plugin:foo.bar", "tool": make_tool("action", "目录专属描述")}])
    );
}

struct CatalogState(SharedToolMap);

impl peri_agent::middleware::state::MiddlewareState for CatalogState {
    fn cwd(&self) -> &str {
        "/tmp"
    }
    fn messages(&self) -> &[peri_agent::messages::BaseMessage] {
        &[]
    }
    fn add_message(&mut self, _: peri_agent::messages::BaseMessage) {}
    fn replace_message(&mut self, _: peri_agent::messages::BaseMessage) -> bool {
        false
    }
    fn current_step(&self) -> usize {
        0
    }
    fn push_recall(&mut self, _: String) {}
    fn drain_recall(&mut self) -> Vec<String> {
        vec![]
    }
    fn v2_queue(&self) -> &peri_agent::session::MessageQueue {
        unreachable!()
    }
    fn local_tools(&self) -> Option<&SharedToolMap> {
        Some(&self.0)
    }
}

/// [回归测试] 已收集的 DiscoverMCP 必须跟随两个发布钩子的当前目录。
#[tokio::test]
async fn test_middleware_publishes_initial_and_replacement_catalog() {
    use peri_agent::middleware::r#trait::Middleware;
    let middleware = crate::mcp::middleware::McpMiddleware::new(make_catalog_pool());
    let discover = middleware
        .collect_tools("/tmp")
        .into_iter()
        .find(|tool| tool.name() == "DiscoverMCP")
        .unwrap();
    middleware
        .before_agent(&mut CatalogState(make_catalog()))
        .await
        .unwrap();
    let request = json!({"method": "search", "params": {"query": "目录专属描述"}});
    let result = discover
        .invoke(request.clone(), ToolContext::new(&[], "/tmp"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&result)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    middleware
        .before_reason_catalog(&mut CatalogState(Arc::new(RwLock::new(Default::default()))))
        .await
        .unwrap();
    let result = discover
        .invoke(request, ToolContext::new(&[], "/tmp"))
        .await
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), json!([]));
}

// ─── search ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn search_hits_all_four_types_with_labels_and_schema() {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(
        &pool,
        make_handle(
            "zz-server",
            vec![
                make_tool("zz_tool", "create zz issue"),
                make_tool("unrelated", "nothing here"),
            ],
            vec![Resource::new("zz://resource/1", "zz resource")],
        ),
    );
    let registry = make_registry_with_skills();
    let tool = DiscoverMCPTool::new(pool, Some(registry));

    let result = invoke(&tool, "search", json!({ "query": "zz" })).await;
    let arr = result.as_array().expect("search 应返回数组");
    assert_eq!(
        arr.len(),
        4,
        "server/tool/resource/skill 各一命中: {result}"
    );

    let types: std::collections::BTreeSet<&str> =
        arr.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types.into_iter().collect::<Vec<_>>(),
        vec!["resource", "server", "skill", "tool"]
    );

    // server 结果带 name/status
    let server = arr.iter().find(|e| e["type"] == "server").unwrap();
    assert_eq!(server["name"], "zz-server");
    assert_eq!(server["status"], "connected");

    // tool 结果带完整 input schema（rmcp camelCase 序列化 inputSchema；供
    // ToolInvoke 衔接）
    let tool_entry = arr.iter().find(|e| e["type"] == "tool").unwrap();
    assert_eq!(tool_entry["server"], "zz-server");
    assert_eq!(tool_entry["tool"]["name"], "zz_tool");
    assert_eq!(
        tool_entry["tool"]["inputSchema"]["properties"]["text"]["type"],
        "string"
    );

    // resource 结果带 uri
    let resource = arr.iter().find(|e| e["type"] == "resource").unwrap();
    assert_eq!(resource["uri"], "zz://resource/1");

    // skill 结果带 server（来自 origin）/name/description
    let skill_entry = arr.iter().find(|e| e["type"] == "skill").unwrap();
    assert_eq!(skill_entry["server"], "zzsrv");
    assert_eq!(
        skill_entry["name"],
        mcp_skills::mcp_skill_name("zzsrv", "zzskill")
    );
}

#[tokio::test]
async fn search_matches_tool_description_and_is_case_insensitive() {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(
        &pool,
        make_handle(
            "srv",
            vec![make_tool("quiet_name", "Secret Weapon X")],
            vec![],
        ),
    );
    let tool = DiscoverMCPTool::new(pool, None);
    let result = invoke(&tool, "search", json!({ "query": "WEAPON x" })).await;
    let arr = result.as_array().unwrap();
    assert_eq!(arr.len(), 1, "描述子串 + 大小写无关: {result}");
    assert_eq!(arr[0]["type"], "tool");
    assert_eq!(arr[0]["tool"]["name"], "quiet_name");
}

#[tokio::test]
async fn search_skill_without_origin_parses_server_from_name() {
    let reg = Arc::new(McpSkillRegistry::new());
    let h: HandleToken = Arc::new(2u32);
    let skill = SkillMetadata {
        name: mcp_skills::mcp_skill_name("plain", "myskill"),
        aliases: Vec::new(),
        description: "plain skill".to_string(),
        ..SkillMetadata::default()
    };
    reg.mark_discovery_started("plain", h.clone());
    reg.mark_discovery_completed("plain", h, vec![skill]);

    let tool = make_tool_box(Some(reg));
    let result = invoke(&tool, "search", json!({ "query": "myskill" })).await;
    let arr = result.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["type"], "skill");
    assert_eq!(arr[0]["server"], "plain", "无 origin 时从全名解析 server");
}

#[tokio::test]
async fn search_empty_result_returns_empty_array() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "search", json!({ "query": "nothing_matches" })).await;
    assert_eq!(result, json!([]), "空结果返回 [] 而非错误对象");
}

#[tokio::test]
async fn search_missing_query_returns_32602() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "search", json!({})).await;
    assert_eq!(result["error"]["code"], -32602);
    assert!(result.get("id").is_none());
}

#[tokio::test]
async fn search_non_string_query_returns_32602() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "search", json!({ "query": 42 })).await;
    assert_eq!(result["error"]["code"], -32602);
}

#[tokio::test]
async fn search_max_results_defaults_to_five() {
    let pool = Arc::new(McpClientPool::new_empty());
    for i in 0..8 {
        insert_handle(&pool, make_handle(&format!("common{i}"), vec![], vec![]));
    }
    let tool = DiscoverMCPTool::new(pool, None);
    let result = invoke(&tool, "search", json!({ "query": "common" })).await;
    assert_eq!(
        result.as_array().unwrap().len(),
        5,
        "缺省 max_results = 5: {result}"
    );
}

#[tokio::test]
async fn search_max_results_capped_at_twenty() {
    let pool = Arc::new(McpClientPool::new_empty());
    let resources: Vec<Resource> = (0..25)
        .map(|i| Resource::new(format!("cap://res/{i}"), format!("r{i}")))
        .collect();
    insert_handle(&pool, make_handle("capsrv", vec![], resources));
    let tool = DiscoverMCPTool::new(pool, None);
    let result = invoke(
        &tool,
        "search",
        json!({ "query": "cap://", "max_results": 100 }),
    )
    .await;
    assert_eq!(
        result.as_array().unwrap().len(),
        20,
        "max_results 上限 clamp 20: {result}"
    );
}

#[tokio::test]
async fn search_explicit_max_results() {
    let pool = Arc::new(McpClientPool::new_empty());
    for i in 0..4 {
        insert_handle(&pool, make_handle(&format!("sub{i}"), vec![], vec![]));
    }
    let tool = DiscoverMCPTool::new(pool, None);
    let result = invoke(&tool, "search", json!({ "query": "sub", "max_results": 2 })).await;
    assert_eq!(result.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn search_non_object_params_returns_32602() {
    let tool = make_tool_box(None);
    let out = tool
        .invoke(
            json!({ "method": "search", "params": "not-an-object" }),
            ToolContext::new(&[], "/tmp"),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["error"]["code"], -32602);
}

#[tokio::test]
async fn search_non_string_query_message_is_query_must_be_a_string() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "search", json!({ "query": 42 })).await;
    assert_eq!(result["error"]["code"], -32602);
    assert_eq!(result["error"]["message"], "query must be a string");
    // 缺失 query 仍走缺失消息（与类型错误区分）
    let missing = invoke(&tool, "search", json!({})).await;
    assert_eq!(missing["error"]["code"], -32602);
    assert_eq!(missing["error"]["message"], "缺少 query 参数（string）");
}

/// 同 type 多条目（≥2 tool、≥2 resource）：排序键完整后结果顺序跨运行
/// 稳定（resource 按 server+uri、tool 按 server+tool.name）。
#[tokio::test]
async fn search_same_type_entries_sorted_stably() {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(
        &pool,
        make_handle(
            "srv",
            vec![
                make_tool("zebra_tool", "z"),
                make_tool("alpha_tool", "z"),
                make_tool("mid_tool", "z"),
            ],
            vec![
                Resource::new("z://res/z1", "z"),
                Resource::new("z://res/a1", "z"),
                Resource::new("z://res/m1", "z"),
            ],
        ),
    );
    let tool = DiscoverMCPTool::new(pool, None);
    let first = invoke(&tool, "search", json!({ "query": "z", "max_results": 20 })).await;
    let arr = first.as_array().expect("search 应返回数组");
    assert_eq!(arr.len(), 6, "3 tool + 3 resource 命中: {first}");

    // 排序：type 字典序 resource < tool；同 type 内 resource 按 uri、tool 按 name
    fn key_str(e: &Value) -> String {
        let (a, b, c) = super::sort_key(e);
        format!("{a}|{b}|{c}")
    }
    let keys: Vec<String> = arr.iter().map(key_str).collect();
    assert_eq!(
        keys,
        vec![
            "resource|srv|z://res/a1",
            "resource|srv|z://res/m1",
            "resource|srv|z://res/z1",
            "tool|srv|alpha_tool",
            "tool|srv|mid_tool",
            "tool|srv|zebra_tool",
        ],
        "统一排序键后的稳定顺序: {first}"
    );

    // 跨运行重复调用结果一致（消除 HashMap 迭代抖动）
    for _ in 0..5 {
        let again = invoke(&tool, "search", json!({ "query": "z", "max_results": 20 })).await;
        assert_eq!(first, again, "重复运行应产出相同序列");
    }
}

/// 截断子集确定：同 type 多条目 + max_results 截断时，多次调用截取的
/// 子集一致（排序稳定 + truncate 截前 N 条）。
#[tokio::test]
async fn search_truncated_subset_deterministic() {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(
        &pool,
        make_handle(
            "srv",
            vec![
                make_tool("zebra_tool", "z"),
                make_tool("alpha_tool", "z"),
                make_tool("mid_tool", "z"),
            ],
            vec![
                Resource::new("z://res/z1", "z"),
                Resource::new("z://res/a1", "z"),
                Resource::new("z://res/m1", "z"),
            ],
        ),
    );
    let tool = DiscoverMCPTool::new(pool, None);
    let first = invoke(&tool, "search", json!({ "query": "z", "max_results": 4 })).await;
    let arr = first.as_array().unwrap();
    assert_eq!(arr.len(), 4, "截断到 4: {first}");
    let keys: Vec<String> = arr
        .iter()
        .map(|e| {
            let (a, b, c) = super::sort_key(e);
            format!("{a}|{b}|{c}")
        })
        .collect();
    assert_eq!(
        keys,
        vec![
            "resource|srv|z://res/a1",
            "resource|srv|z://res/m1",
            "resource|srv|z://res/z1",
            "tool|srv|alpha_tool",
        ],
        "截断子集应确定: {first}"
    );
    for _ in 0..5 {
        let again = invoke(&tool, "search", json!({ "query": "z", "max_results": 4 })).await;
        assert_eq!(first, again, "重复运行截断子集一致");
    }
}

// ─── list ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn list_three_domain_summary() {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(
        &pool,
        make_handle(
            "srv",
            vec![make_tool("t1", "d"), make_tool("t2", "d")],
            vec![Resource::new("file:///a", "a")],
        ),
    );
    let registry = make_registry_with_skills();
    let tool = DiscoverMCPTool::new(pool, Some(registry));

    let result = invoke(&tool, "list", json!({ "server": "srv" })).await;
    assert_eq!(result["server"], "srv");
    assert_eq!(result["tools"], json!(["t1", "t2"]));
    assert_eq!(result["resources"], json!(["file:///a"]));
    assert_eq!(result["skills"], json!([]), "srv 无远端 skill");
}

#[tokio::test]
async fn list_single_domain() {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(
        &pool,
        make_handle(
            "srv",
            vec![make_tool("t1", "d")],
            vec![Resource::new("file:///a", "a")],
        ),
    );
    let tool = DiscoverMCPTool::new(pool, None);

    let tools = invoke(&tool, "list", json!({ "server": "srv", "domain": "tools" })).await;
    assert_eq!(tools, json!(["t1"]));
    let resources = invoke(
        &tool,
        "list",
        json!({ "server": "srv", "domain": "resources" }),
    )
    .await;
    assert_eq!(resources, json!(["file:///a"]));
    let skills = invoke(
        &tool,
        "list",
        json!({ "server": "srv", "domain": "skills" }),
    )
    .await;
    assert_eq!(skills, json!([]));
}

#[tokio::test]
async fn list_unknown_domain_returns_32602() {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(&pool, make_handle("srv", vec![], vec![]));
    let tool = DiscoverMCPTool::new(pool, None);
    let result = invoke(
        &tool,
        "list",
        json!({ "server": "srv", "domain": "prompts" }),
    )
    .await;
    assert_eq!(result["error"]["code"], -32602);
}

#[tokio::test]
async fn list_missing_server_returns_32602() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "list", json!({})).await;
    assert_eq!(result["error"]["code"], -32602);
}

#[tokio::test]
async fn list_unknown_server_returns_32000() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "list", json!({ "server": "ghost" })).await;
    assert_eq!(result["error"]["code"], -32000);
    assert!(result["error"]["message"]
        .as_str()
        .unwrap()
        .contains("ghost"));
}

#[tokio::test]
async fn list_not_connected_returns_32000() {
    let pool = Arc::new(McpClientPool::new_empty());
    let mut handle = make_handle("srv", vec![], vec![]);
    Arc::get_mut(&mut handle).unwrap().status = ClientStatus::Failed("boom".to_string());
    insert_handle(&pool, handle);
    let tool = DiscoverMCPTool::new(pool, None);
    let result = invoke(&tool, "list", json!({ "server": "srv" })).await;
    assert_eq!(result["error"]["code"], -32000);
}

// ─── detail ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn detail_full_fields_peer_none() {
    let pool = Arc::new(McpClientPool::new_empty());
    insert_handle(
        &pool,
        make_handle(
            "srv",
            vec![make_tool("t1", "d"), make_tool("t2", "d")],
            vec![Resource::new("file:///a", "a")],
        ),
    );
    let registry = make_registry_with_skills(); // zzsrv 有 1 skill
    let tool = DiscoverMCPTool::new(pool, Some(registry));

    let result = invoke(&tool, "detail", json!({ "server": "srv" })).await;
    assert_eq!(result["server"], "srv");
    assert_eq!(result["status"], "connected");
    assert_eq!(result["oauth_status"], "authorized");
    assert_eq!(result["source"], "project");
    assert_eq!(result["url"], "https://srv.example.com/mcp");
    assert_eq!(result["tool_count"], 2);
    assert_eq!(result["resource_count"], 1);
    assert_eq!(result["skill_count"], 0);
    // peer = None 分支：不产生 protocol_version/capabilities 字段
    assert!(result.get("protocol_version").is_none());
    assert!(result.get("capabilities").is_none());
}

#[tokio::test]
async fn detail_unknown_server_returns_32000() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "detail", json!({ "server": "ghost" })).await;
    assert_eq!(result["error"]["code"], -32000);
}

#[tokio::test]
async fn detail_not_connected_returns_32000() {
    let pool = Arc::new(McpClientPool::new_empty());
    let mut handle = make_handle("srv", vec![], vec![]);
    Arc::get_mut(&mut handle).unwrap().status = ClientStatus::Disconnected;
    insert_handle(&pool, handle);
    let tool = DiscoverMCPTool::new(pool, None);
    let result = invoke(&tool, "detail", json!({ "server": "srv" })).await;
    assert_eq!(result["error"]["code"], -32000);
}

#[tokio::test]
async fn detail_missing_server_param_returns_32602() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "detail", json!({})).await;
    assert_eq!(result["error"]["code"], -32602);
}

/// builtin 实例的来源标签（IF-D2 传播面：`config_source_str` 的新臂）。
#[tokio::test]
async fn detail_reports_builtin_source_label() {
    let pool = Arc::new(McpClientPool::new_empty());
    let mut handle = make_handle("web", vec![make_tool("WebSearch", "d")], vec![]);
    Arc::get_mut(&mut handle).unwrap().source = Some(ConfigSource::Builtin {
        instance: "web".to_string(),
    });
    insert_handle(&pool, handle);
    let tool = DiscoverMCPTool::new(pool, None);

    let result = invoke(&tool, "detail", json!({ "server": "web" })).await;
    assert_eq!(
        result["source"], "builtin",
        "builtin 来源不得退化成其它标签"
    );
    assert_eq!(result["server"], "web");
    assert_eq!(result["tool_count"], 1);
}

// ─── 未知 method / 错误对象结构 ────────────────────────────────────────────

#[tokio::test]
async fn unknown_method_returns_32601() {
    let tool = make_tool_box(None);
    let result = invoke(&tool, "call", json!({ "server": "srv" })).await;
    assert_eq!(result["error"]["code"], -32601);
    assert_eq!(
        result,
        json!({ "error": { "code": -32601, "message": "未知 method: call" } }),
        "错误对象结构 {{error:{{code,message}}}} 且无 id"
    );
}

#[tokio::test]
async fn missing_method_returns_32602() {
    let tool = make_tool_box(None);
    let out = tool
        .invoke(json!({}), ToolContext::new(&[], "/tmp"))
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["error"]["code"], -32602);
    assert!(result.get("id").is_none());
}

// ─── 只读断言（验收 6 半边）：空 services 池 + 空 registry 不 panic ─────────

#[tokio::test]
async fn empty_pool_and_registry_search_and_list_do_not_panic() {
    // new_empty 只建池不建 services；registry 为 None
    let tool = make_tool_box(None);

    let search = invoke(&tool, "search", json!({ "query": "any" })).await;
    assert_eq!(search, json!([]), "空环境 search 返回空数组");

    let list = invoke(&tool, "list", json!({ "server": "any" })).await;
    assert_eq!(list["error"]["code"], -32000);

    let detail = invoke(&tool, "detail", json!({ "server": "any" })).await;
    assert_eq!(detail["error"]["code"], -32000);
}

include!("discover_tool_test/result_ordering_and_limits.rs");

#[tokio::test]
async fn diagnostic_discovery_respects_board_inheritance_and_host_only_commands() {
    let pool = Arc::new(McpClientPool::new_empty());
    let mut handle = make_handle(
        "peri",
        vec![
            make_tool("BoardPlan", "Plan work"),
            make_tool("BoardClaim", "Worker lease"),
            make_tool("Bash", "Run a command"),
        ],
        vec![
            Resource::new("board://changes", "changes"),
            Resource::new("workspace://git/ref", "branch"),
        ],
    );
    Arc::make_mut(&mut handle).source = Some(ConfigSource::Builtin {
        instance: "peri".into(),
    });
    insert_handle(&pool, handle);
    let discover = DiscoverMCPTool::new(Arc::clone(&pool), None).with_session_id("parent");
    for session in ["parent", "child"] {
        for (method, params) in [
            ("list", json!({"server":"peri"})),
            ("search", json!({"query":"Board"})),
        ] {
            let output = discover
                .invoke(
                    json!({"method":method,"params":params}),
                    ToolContext::new(&[], ".").with_session_identity(session, "turn"),
                )
                .await
                .unwrap();
            assert_eq!(
                output.contains("BoardPlan"),
                session == "parent",
                "{output}"
            );
            assert_eq!(
                output.contains("board://changes"),
                session == "parent",
                "{output}"
            );
            assert!(!output.contains("BoardClaim"), "{output}");
            if method == "list" {
                assert!(
                    output.contains("Bash") && output.contains("workspace://git/ref"),
                    "{output}"
                );
            }
        }
    }
    let child =
        crate::mcp::resource_tool::McpResourceTool::new(pool, Arc::new(McpSkillRegistry::new()))
            .with_denied_resource_prefixes(["board://"]);
    assert!(!child.description().contains("board://"));
    assert!(child.description().contains("workspace://git/ref"));
}
