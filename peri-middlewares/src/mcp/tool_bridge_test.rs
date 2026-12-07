use super::Arc;
use super::McpClientHandle;
use super::McpClientPool;
use super::McpToolBridge;
use super::Tool;
use super::ToolCallError;
use super::MAX_TOOL_DESCRIPTION_BYTES;
use super::TOOL_CALL_TIMEOUT;
use crate::mcp::client::ClientStatus;
use peri_agent::tools::BaseTool as _;
use rmcp::handler::server::ServerHandler;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::mcp::current_invocation_fixture::CurrentInvocationFixture;

fn make_tool(name: &str, description: Option<&str>) -> Tool {
    let json = serde_json::json!({
        "name": name,
        "description": description.unwrap_or(""),
        "inputSchema": {
            "type": "object",
            "properties": { "path": { "type": "string" } }
        }
    });
    serde_json::from_value(json).unwrap()
}

fn make_disconnected_handle(name: &str) -> Arc<McpClientHandle> {
    Arc::new(McpClientHandle {
        call_gate: Default::default(),
        name: name.to_string(),
        version: None,
        connected_at: None,
        protocol_version: None,
        cache_version: None,
        peer: None,
        tools: vec![],
        resources: vec![],
        status: ClientStatus::Failed("connection lost".to_string()),
        oauth_status: Default::default(),
        source: None,
        url: None,
        skills_capable: false,
    })
}

#[test]
fn remote_workspace_direct_promotion_preserves_app_only_visibility() {
    let hidden: Tool = serde_json::from_value(serde_json::json!({
        "name": "app_only",
        "inputSchema": {"type": "object", "properties": {}},
        "_meta": {"ui": {"visibility": ["app"]}}
    }))
    .unwrap();
    let visible = make_tool("Read", Some("read fixture"));
    let mut handle = (*make_disconnected_handle("workspace")).clone();
    handle.status = ClientStatus::Connected;
    handle.source = Some(super::super::config::ConfigSource::WorkspaceRemote);
    handle.tools = vec![hidden, visible];
    let pool = Arc::new(McpClientPool::new_pending());
    pool.clients
        .write()
        .insert("workspace".to_string(), Arc::new(handle));
    let bridges = super::build_typed_tool_bridges(&pool);
    let hidden = bridges
        .iter()
        .find(|bridge| bridge.name() == "app_only")
        .unwrap();
    assert!(hidden.is_direct());
    assert!(!hidden.visible_to_model());
    assert_eq!(hidden.mcp_server_name(), Some("workspace"));
    assert_eq!(hidden.mcp_tool_name(), Some("app_only"));
    let visible = bridges
        .iter()
        .find(|bridge| bridge.name() == "Read")
        .unwrap();
    assert!(visible.is_direct());
    assert!(visible.visible_to_model());
}

#[test]
fn test_new_creates_correct_full_name() {
    let tool = make_tool("read_file", Some("Read a file"));
    let handle = make_disconnected_handle("fs");
    let bridge = McpToolBridge::new("fs", &tool, handle);
    assert_eq!(bridge.name(), "mcp__fs__read_file");
}

#[test]
fn test_new_sanitizes_dots_in_names() {
    let tool = make_tool("web.reader", Some("Fetch URL"));
    let handle = make_disconnected_handle("plugin.ctx");
    let bridge = McpToolBridge::new("plugin.ctx", &tool, handle);
    // full_name 净化了非法字符
    assert_eq!(bridge.name(), "mcp__plugin_ctx__web_reader");
    // 但内部 tool_name 保留原始值用于 MCP 协议调用
    assert_eq!(bridge.tool_name, "web.reader");
    assert_eq!(bridge.server_name, "plugin.ctx");
}

#[test]
fn test_new_sanitizes_colons_in_names() {
    let tool = make_tool("query-docs", Some("Query docs"));
    let handle = make_disconnected_handle("context7");
    let bridge = McpToolBridge::new("plugin:context7:context7", &tool, handle);
    assert_eq!(bridge.name(), "mcp__plugin_context7_context7__query-docs");
    assert_eq!(bridge.tool_name, "query-docs");
}

#[test]
fn test_new_creates_correct_description() {
    let tool = make_tool("read_file", Some("Read a file"));
    let handle = make_disconnected_handle("fs");
    let bridge = McpToolBridge::new("fs", &tool, handle);
    assert_eq!(bridge.description(), "[MCP:fs] Read a file");
}

#[test]
fn test_new_preserves_input_schema() {
    let tool = make_tool("read_file", None);
    let handle = make_disconnected_handle("fs");
    let bridge = McpToolBridge::new("fs", &tool, handle);
    let params = bridge.parameters();
    assert!(params.get("properties").is_some());
}

#[test]
fn test_new_empty_description() {
    let tool = make_tool("read_file", None);
    let handle = make_disconnected_handle("fs");
    let bridge = McpToolBridge::new("fs", &tool, handle);
    assert_eq!(bridge.description(), "[MCP:fs] ");
}

#[tokio::test]
async fn test_invoke_not_connected() {
    let tool = make_tool("read_file", None);
    let handle = make_disconnected_handle("fs");
    let bridge = McpToolBridge::new("fs", &tool, handle);
    let result = bridge
        .invoke(
            serde_json::json!({}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await;
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("未连接"));
}

#[test]
fn test_format_content_text_only() {
    let contents = vec![rmcp::model::ContentBlock::text("hello")];
    assert_eq!(super::format_contents(&contents), "hello");
}

#[test]
fn test_format_content_mixed() {
    let contents = vec![
        rmcp::model::ContentBlock::text("line1"),
        rmcp::model::ContentBlock::text("line2"),
    ];
    assert_eq!(super::format_contents(&contents), "line1\nline2");
}

struct CatalogDispatcher(Vec<peri_acp_types::tools::EffectiveToolDefinition>);

#[async_trait::async_trait]
impl peri_acp_types::tools::EffectiveToolDispatcher for CatalogDispatcher {
    async fn dispatch(
        &self,
        _call: peri_acp_types::tools::EffectiveToolCall,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<peri_acp_types::tools::ToolOutput, peri_acp_types::tools::EffectiveToolError> {
        Ok(peri_acp_types::tools::ToolOutput::from_legacy(String::new()))
    }

    fn tools(&self) -> Vec<peri_acp_types::tools::EffectiveToolDefinition> {
        self.0.clone()
    }

    fn admitted_mcp_tool_name(&self, server_name: &str, wire_tool_name: &str) -> Option<String> {
        let name = super::effective_mcp_tool_name(server_name, wire_tool_name);
        self.0
            .iter()
            .find(|tool| tool.name == name)
            .map(|tool| tool.name.clone())
    }
}

#[test]
fn app_allowed_tools_intersects_resource_visibility_and_canonical_catalog() {
    let tool = |name: &str, resource: &str, visibility: &str| {
        serde_json::from_value::<Tool>(serde_json::json!({
            "name": name,
            "description": name,
            "inputSchema": {"type": "object"},
            "_meta": {"ui": {"resourceUri": resource, "visibility": [visibility]}}
        }))
        .unwrap()
    };
    let tools = vec![
        tool("app_only", "ui://app", "app"),
        tool("other_resource", "ui://other", "app"),
        tool("model_only", "ui://app", "model"),
    ];
    let dispatcher = CatalogDispatcher(vec![
        peri_acp_types::tools::EffectiveToolDefinition {
            name: "mcp__server__app_only".into(),
            description: String::new(),
            parameters: serde_json::json!({}),
        },
        peri_acp_types::tools::EffectiveToolDefinition {
            name: "mcp__server__other_resource".into(),
            description: String::new(),
            parameters: serde_json::json!({}),
        },
    ]);

    assert_eq!(
        super::app_allowed_tools("server", "ui://app", &tools, &dispatcher),
        std::collections::HashMap::from([("app_only".into(), "mcp__server__app_only".into())])
    );
}

struct BoundDispatcher;

#[async_trait::async_trait]
impl peri_acp_types::tools::EffectiveToolDispatcher for BoundDispatcher {
    async fn dispatch(
        &self,
        _call: peri_acp_types::tools::EffectiveToolCall,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<peri_acp_types::tools::ToolOutput, peri_acp_types::tools::EffectiveToolError> {
        Ok(peri_acp_types::tools::ToolOutput::from_legacy(String::new()))
    }

    fn tools(&self) -> Vec<peri_acp_types::tools::EffectiveToolDefinition> {
        vec![]
    }

    fn admitted_mcp_tool_name(&self, server: &str, wire_name: &str) -> Option<String> {
        (server == "alpha" && wire_name == "Read").then(|| "Read".to_string())
    }
}

#[test]
fn app_allowed_tools_uses_admitted_binding_when_raw_names_collide() {
    let tool: Tool = serde_json::from_value(serde_json::json!({
        "name": "Read",
        "inputSchema": {"type": "object"},
        "_meta": {"ui": {"resourceUri": "ui://app", "visibility": ["app"]}}
    }))
    .unwrap();
    assert_eq!(
        super::app_allowed_tools(
            "alpha",
            "ui://app",
            std::slice::from_ref(&tool),
            &BoundDispatcher
        ),
        std::collections::HashMap::from([("Read".into(), "Read".into())])
    );
    assert!(super::app_allowed_tools("zulu", "ui://app", &[tool], &BoundDispatcher).is_empty());
}

#[test]
fn test_build_tool_bridges_filters_app_only_tool_from_model_catalog() {
    let pool = Arc::new(McpClientPool::new_empty());
    let tool: Tool = serde_json::from_value(serde_json::json!({
        "name": "app_only",
        "description": "App only",
        "inputSchema": {"type": "object"},
        "_meta": {"ui": {"visibility": ["app"]}}
    }))
    .unwrap();
    pool.clients.write().insert(
        "apps".to_string(),
        Arc::new(McpClientHandle {
            call_gate: Default::default(),
            name: "apps".to_string(),
            version: None,
            connected_at: None,
            protocol_version: None,
            cache_version: None,
            peer: None,
            tools: vec![tool],
            resources: vec![],
            status: ClientStatus::Connected,
            oauth_status: Default::default(),
            source: None,
            url: None,
            skills_capable: false,
        }),
    );
    let bridges = super::build_tool_bridges(&pool);
    assert_eq!(bridges.len(), 1);
    assert!(!bridges[0].visible_to_model());
}

#[test]
fn test_build_tool_bridges_empty_pool() {
    let pool = Arc::new(McpClientPool::new_empty());
    let bridges = super::build_tool_bridges(&pool);
    assert!(bridges.is_empty());
}

// ── IF-D13：builtin 直连性声明（E-03）────────────────────────────────────────

fn connected_handle(name: &str, tools: Vec<Tool>) -> Arc<McpClientHandle> {
    Arc::new(McpClientHandle {
        call_gate: Default::default(),
        name: name.to_string(),
        version: None,
        connected_at: None,
        protocol_version: None,
        cache_version: None,
        peer: None,
        tools,
        resources: vec![],
        status: ClientStatus::Connected,
        oauth_status: Default::default(),
        source: (name != "external").then(|| crate::mcp::config::ConfigSource::Builtin {
            instance: name.to_string(),
        }),
        url: None,
        skills_capable: false,
    })
}

/// 类型化构造必须对**声明的** builtin 工具应用 direct；未类型化版本逐位保持 deferred。
///
/// 三个断言面：
/// 1. builtin 声明 direct 的工具 → 原名与 `is_direct()`；
/// 2. 外部 server 用同名工具（保留名接管的等价输入）**不**获得 direct——判定只按
///    「已实现 builtin 实例的声明表」，不按工具名反查；
/// 3. public `build_tool_bridges` 在两种输入下都全 deferred，保持前缀名。
#[test]
fn typed_bridges_apply_declared_direct_only_for_builtin_instances() {
    let pool = Arc::new(McpClientPool::new_empty());
    pool.clients.write().insert(
        "web".to_string(),
        connected_handle(
            "web",
            vec![make_tool("WebSearch", None), make_tool("WebFetch", None)],
        ),
    );
    pool.clients.write().insert(
        "artifact".to_string(),
        connected_handle("artifact", vec![make_tool("artifact", None)]),
    );
    // 外部 server 使用与 builtin 相同的工具名：不得被当作 builtin 一等工具放行。
    pool.clients.write().insert(
        "external".to_string(),
        connected_handle(
            "external",
            vec![make_tool("WebSearch", None), make_tool("artifact", None)],
        ),
    );

    let typed = super::build_typed_tool_bridges(&pool);
    let boxed = super::build_tool_bridges(&pool);
    assert_eq!(boxed.len(), typed.len());

    let direct_of = |name: &str| {
        typed
            .iter()
            .find(|bridge| bridge.name() == name)
            .unwrap_or_else(|| panic!("缺少 bridge: {name}"))
            .is_direct()
    };
    // 1. 声明的 builtin direct（名字与 IF-D5 冻结字面量逐字一致）。
    assert!(direct_of("WebSearch"));
    assert!(direct_of("WebFetch"));
    assert!(direct_of("artifact"));
    // 2. 外部 server 的同名工具保持 deferred。
    assert!(!direct_of("mcp__external__WebSearch"));
    assert!(!direct_of("mcp__external__artifact"));
    // 3. 未类型化版本全 deferred（行为逐位不变）。
    assert!(boxed.iter().all(|bridge| !bridge.is_direct()));
    assert!(typed.iter().any(|bridge| bridge.is_direct()));
}

/// typed 构造应用声明 direct 原名，public 构造保持 deferred 前缀名。
#[test]
fn typed_and_deferred_builders_differ_only_in_direct_flag() {
    let pool = Arc::new(McpClientPool::new_empty());
    let handle = connected_handle("web", vec![make_tool("WebSearch", None)]);
    pool.clients
        .write()
        .insert("web".to_string(), Arc::clone(&handle));

    let mut direct = super::build_typed_tool_bridges(&pool);
    let mut deferred = super::build_deferred_tool_bridges(&pool);
    assert_eq!(direct.len(), 1);
    assert_eq!(deferred.len(), 1);
    assert!(direct[0].is_direct());
    assert!(!deferred[0].is_direct());

    assert_eq!(direct[0].name(), "WebSearch");
    assert_eq!(deferred[0].name(), "mcp__web__WebSearch");
    assert_eq!(
        direct[0].original_tool_name(),
        deferred[0].original_tool_name()
    );
    assert_eq!(direct[0].mcp_server_name(), deferred[0].mcp_server_name());
    assert_eq!(direct[0].parameters(), deferred[0].parameters());
    assert_eq!(direct[0].visible_to_model(), deferred[0].visible_to_model());
    // generation 与 binding leases 传递不得因提取 deferred 版本而丢失。
    {
        let combined_direct = direct.iter_mut().chain(deferred.iter_mut());
        for bridge in combined_direct {
            assert_eq!(bridge.server_generation, pool.handle_generation(&handle));
            assert!(bridge.binding_leases.is_some());
        }
    }
}

// ── R29：桥层外层超时面（`builtin_tool_call_surfaces_timeout_error_after_bridge_deadline`）──
//
// 证据边界（诚实声明）：本用例驱动的是**真实链路**——生产 `spawn_builtin_transport_with_handler`
// （真实 `tokio::io::duplex` + 真实 `rmcp::serve_server` + 真实 server task）→ 生产
// `serve_client_auto`（真实 Auto lifecycle 握手）→ 生产 `McpToolBridge::invoke`
// （`:265` 的 `tokio::time::timeout(TOOL_CALL_TIMEOUT, peer.call_tool(..))`）。
// **只有** handler 的工具体内核是替身：它停在闸门上（延迟夹具），用来制造「调用超过
// 桥 deadline」的唯一条件。虚拟时钟只停在本用例的 runtime 上（`tokio::time::pause()`），
// 因此不需要真等 120 秒，也不改生产常量。

/// 延迟夹具的 server 半边：与生产 builtin handler 同形（不覆写 `discover`、只声明
/// tools 能力），唯一差别是 `call_tool` 在闸门上等（闸门由用例显式放行）。
#[derive(Clone)]
struct DelayedCallHandler {
    release: Arc<tokio::sync::Notify>,
    released: Arc<AtomicBool>,
    finished: Arc<tokio::sync::Notify>,
    entered_count: Arc<AtomicUsize>,
    completed: Arc<AtomicBool>,
    dropped_count: Arc<AtomicUsize>,
}

/// 在飞 handler future 的 `Drop` 哨兵：区分「被取消（drop 且未完成）」与「正常完成」。
struct InFlightSentinel {
    dropped_count: Arc<AtomicUsize>,
}

impl Drop for InFlightSentinel {
    fn drop(&mut self) {
        self.dropped_count.fetch_add(1, Ordering::SeqCst);
    }
}

impl DelayedCallHandler {
    fn new() -> Self {
        Self {
            release: Arc::new(tokio::sync::Notify::new()),
            released: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(tokio::sync::Notify::new()),
            entered_count: Arc::new(AtomicUsize::new(0)),
            completed: Arc::new(AtomicBool::new(false)),
            dropped_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// 放行**所有**后续调用（粘滞）：第二次 `invoke` 不再停在闸门上。
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.release.notify_waiters();
    }

    fn entered_count(&self) -> usize {
        self.entered_count.load(Ordering::SeqCst)
    }

    fn dropped_count(&self) -> usize {
        self.dropped_count.load(Ordering::SeqCst)
    }

    fn completed(&self) -> bool {
        self.completed.load(Ordering::SeqCst)
    }
}

impl ServerHandler for DelayedCallHandler {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
        .with_server_info(rmcp::model::Implementation::new(
            "peri-r29-delayed",
            "tool_bridge_test",
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        Ok(rmcp::model::ListToolsResult::with_all_items(vec![
            delayed_tool(),
        ]))
    }

    async fn call_tool(
        &self,
        _request: rmcp::model::CallToolRequestParams,
        _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        self.entered_count.fetch_add(1, Ordering::SeqCst);
        let _sentinel = InFlightSentinel {
            dropped_count: Arc::clone(&self.dropped_count),
        };
        while !self.released.load(Ordering::SeqCst) {
            let notified = self.release.notified();
            if self.released.load(Ordering::SeqCst) {
                break;
            }
            notified.await;
        }
        self.completed.store(true, Ordering::SeqCst);
        self.finished.notify_waiters();
        Ok(rmcp::model::CallToolResponse::Complete(
            rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
                "r29-delayed-ok",
            )]),
        ))
    }
}

/// 延迟夹具声明的**原始**工具名 `cron_list`（effective name 由 bridge 派生为 `mcp__cron__cron_list`）。
fn delayed_tool() -> Tool {
    serde_json::from_value(serde_json::json!({
        "name": "cron_list",
        "description": "R29 延迟夹具工具（server 侧停在闸门上）",
        "inputSchema": { "type": "object", "properties": {} }
    }))
    .expect("夹具工具必须能被 rmcp Tool 接收")
}

/// R29 / 子计划 L §`builtin_tool_call_surfaces_timeout_error_after_bridge_deadline`：
/// 延迟夹具不返回 ⇒ 桥层在 `TOOL_CALL_TIMEOUT` 到期后返回 **typed 超时错误**
/// （文案逐字含 server / tool / 秒数，不含路径与参数）。
///
/// 三个观测面都不靠「只断言返回 Err」：
/// 1. **deadline 面**：虚拟耗时 ≥ `TOOL_CALL_TIMEOUT`（120s）且 typed 变体
///    `ToolCallError::Timeout { timeout_secs: 120 }`；Display 与冻结模板逐字相等，
///    且**不含**输入里的路径 / 凭据形态标记（脱敏不是巧合）；
/// 2. **在飞面**：到期返回的那一刻，server 侧已进入本次 `tools/call`（`entered_count == 1`）
///    且**尚未完成**、`Drop` 哨兵未触发 ⇒ 桥的 deadline 到期只取消了**客户端等待**，
///    没有取消 server 侧执行（子计划 V 硬约束：「不得把 client timeout 当作 server
///    自动取消成功」）；
/// 3. **收敛面**：放行延迟夹具 ⇒ 被弃置的那次调用在 server 侧正常跑完且**无重放**
///    （`entered_count` 仍为 1）；同一条链路（同一 client service / 同一 bridge）随后
///    仍能完成一次完整往返；收尾 `close_with_timeout` + `converge` 后 client service
///    与 builtin server task 都收敛（`Quit`），server 侧无残留执行。
#[tokio::test]
async fn builtin_tool_call_surfaces_timeout_error_after_bridge_deadline() {
    // 真实 builtin 链路（生产装配函数）：真实 duplex + 真实 `serve_server` + 真实 task 归属。
    let handler = DelayedCallHandler::new();
    let transport =
        crate::mcp::builtin::runtime::spawn_builtin_transport_with_handler("cron", handler.clone());
    let crate::mcp::builtin::runtime::BuiltinTransport {
        io,
        mut server_task,
        ..
    } = transport;
    let mut service = crate::mcp::client::serve_client_auto(
        io,
        &crate::mcp::apps::McpCapabilityProfile::disabled(),
        std::time::Duration::from_secs(5),
    )
    .await
    .expect("夹具握手不得超时（同进程链路）")
    .expect("夹具握手不得失败");
    let peer = service.peer().clone();

    let pool = Arc::new(McpClientPool::new_empty());
    let manager: Arc<dyn peri_acp_types::tasks::TaskManager> =
        Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
    pool.bind_session_task_manager("deadline-session", &manager);
    let tool = delayed_tool();
    let bridge = McpToolBridge::new(
        "cron",
        &tool,
        Arc::new(McpClientHandle {
            call_gate: Default::default(),
            name: "cron".to_string(),
            version: None,
            connected_at: None,
            protocol_version: None,
            cache_version: None,
            peer: Some(peer),
            tools: vec![tool.clone()],
            resources: vec![],
            status: ClientStatus::Connected,
            oauth_status: Default::default(),
            source: None,
            url: None,
            skills_capable: false,
        }),
    )
    .with_output_store(&pool, Some("deadline-session"));
    assert_eq!(bridge.name(), "mcp__cron__cron_list");

    // 输入带「路径形态」与「凭据形态」标记：超时文案必须逐字只含 server / tool / 秒数。
    const PATH_MARKER: &str = "/tmp/peri-r29-delayed-fixture.w2stall";
    const CREDENTIAL_MARKER: &str = "fixture-placeholder-unused-not-a-credential";
    let input = serde_json::json!({
        "prompt": PATH_MARKER,
        "token": CREDENTIAL_MARKER,
    });
    let followup = serde_json::json!({ "expression": "*/5 * * * *" });
    let fixture = CurrentInvocationFixture::new(
        "deadline-session",
        "mcp__cron__cron_list",
        &[input.clone(), followup.clone()],
    )
    .await;

    // 虚拟时钟（只本用例）：不真等 120s，也不改生产常量。
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let outcome = bridge.invoke(input.clone(), fixture.context(0, ".")).await;
    let elapsed = started.elapsed();
    tokio::time::resume();

    // ① deadline 面：typed 变体 + 逐字文案 + 脱敏。
    // `REGISTERED_TIMEOUT_SECS` 是 §7.3 / R29 **登记在案的冻结值**（字面量）：不引用常量，
    // 否则断言会与实现同义反复（改常量即跟着改断言，抓不住「值改动 = 语义变更」）。
    const REGISTERED_TIMEOUT_SECS: u64 = 120;
    assert_eq!(
        TOOL_CALL_TIMEOUT,
        std::time::Duration::from_secs(REGISTERED_TIMEOUT_SECS),
        "R29 登记的外层上界必须是 {REGISTERED_TIMEOUT_SECS}s（值改动属语义变更，必须重新登记）"
    );
    let error = outcome.expect_err("延迟夹具不返回 ⇒ 调用必须报错，不得静默成功");
    let text = error.to_string();
    let typed = error
        .downcast_ref::<ToolCallError>()
        .unwrap_or_else(|| panic!("必须浮出 typed ToolCallError，实际: {error:?}"));
    assert!(
        matches!(
            typed,
            ToolCallError::Timeout {
                server,
                tool,
                timeout_secs,
            } if server == "cron" && tool == "cron_list" && *timeout_secs == REGISTERED_TIMEOUT_SECS
        ),
        "必须是 Timeout{{server: cron, tool: cron_list, timeout_secs: {REGISTERED_TIMEOUT_SECS}}}，实际: {typed:?}"
    );
    assert_eq!(
        text,
        format!("MCP 服务器 \"cron\" 工具 \"cron_list\" 调用超时 ({REGISTERED_TIMEOUT_SECS}s)"),
        "超时文案必须与冻结模板逐字相等"
    );
    assert!(
        !text.contains(PATH_MARKER) && !text.contains(CREDENTIAL_MARKER),
        "超时文案不得回显入参（路径 / 凭据形态标记）: {text}"
    );
    let deadline = std::time::Duration::from_secs(REGISTERED_TIMEOUT_SECS);
    assert!(
        elapsed >= deadline,
        "虚拟耗时不得短于 deadline（{elapsed:?} 应至少为 {REGISTERED_TIMEOUT_SECS}s）"
    );

    // ② 在飞面：到期时 server 侧已进入、未完成、未被取消。
    assert_eq!(
        handler.entered_count(),
        1,
        "本次 tools/call 必须真的到达 server 侧 handler（否则「超时」可能是空跑）"
    );
    assert!(
        !handler.completed(),
        "到期返回时必须仍在飞（延迟夹具未放行、未完成）"
    );
    assert_eq!(
        handler.dropped_count(),
        0,
        "桥的 deadline 到期不得取消 server 侧执行（Drop 哨兵为 0 才是「client timeout ≠ server 取消」）"
    );

    // ③ 收敛面：放行被弃置的那次调用（无重放）→ 同一链路仍可服务 → 有界关闭。
    handler.release();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        handler.finished.notified(),
    )
    .await
    .expect("放行后被弃置的调用必须在有界等待内跑完（server 侧不得留在飞）");
    assert!(handler.completed(), "放行后替身必须正常完成");
    assert_eq!(
        handler.entered_count(),
        1,
        "被弃置的调用收敛不得引出重放（tools/call 仍应恰一次）"
    );

    let after = bridge
        .invoke(followup, fixture.context(1, "."))
        .await
        .expect("deadline 到期后同一条链路（client service / bridge）必须仍可服务");
    assert_eq!(after, "r29-delayed-ok");
    assert_eq!(handler.entered_count(), 2);

    let client_exit = service
        .close_with_timeout(crate::mcp::builtin::runtime::BUILTIN_CONVERGE_TIMEOUT)
        .await
        .expect("client service 关闭不得 join 失败");
    let server_exit = server_task
        .converge(crate::mcp::builtin::runtime::BUILTIN_CONVERGE_TIMEOUT)
        .await;
    assert!(
        matches!(
            server_exit,
            crate::mcp::builtin::runtime::BuiltinServerExit::Quit(_)
        ),
        "builtin server task 必须在有界收敛内靠 EOF 自然退出（不得 abort）: {server_exit:?}"
    );
    println!(
        "[R29 bridge] elapsed={elapsed:?} timeout=true timeout_secs={REGISTERED_TIMEOUT_SECS} text={text:?} entered={} in_flight_at_deadline=true server_side_dropped_at_deadline=0 replay=0 after_deadline_call=ok client_exit={client_exit:?} server_task={server_exit:?}",
        handler.entered_count()
    );
}
/// 固定 raw 结果的真实 MCP server 夹具：工具每次调用返回同一份 `CallToolResult`
/// （按线上 JSON 构造，覆盖多模态 content / structuredContent / `_meta` / `isError`）。
struct RawResultHandler {
    tool: Tool,
    result: rmcp::model::CallToolResult,
}

impl ServerHandler for RawResultHandler {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
        .with_server_info(rmcp::model::Implementation::new(
            "peri-raw-fixture",
            "tool_bridge_test",
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        Ok(rmcp::model::ListToolsResult::with_all_items(vec![self
            .tool
            .clone()]))
    }

    async fn call_tool(
        &self,
        _request: rmcp::model::CallToolRequestParams,
        _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        Ok(rmcp::model::CallToolResponse::Complete(self.result.clone()))
    }
}

/// 建立「真实 duplex + 真实 serve_server + 真实 bridge」的夹具，返回 bridge、会话
/// 上下文工厂与关闭句柄。`result` 按线上 JSON 构造（含未知顶层键时由 rmcp 解析规则决定）。
async fn raw_result_fixture(
    session_id: &str,
    result: serde_json::Value,
) -> (
    McpToolBridge,
    CurrentInvocationFixture,
    crate::mcp::builtin::runtime::BuiltinServerTask,
    crate::mcp::client::McpServiceWrapper,
    Arc<McpClientPool>,
) {
    let tool: Tool = serde_json::from_value(serde_json::json!({
        "name": "raw_fixture",
        "description": "raw 结果保真夹具",
        "inputSchema": { "type": "object", "properties": {} }
    }))
    .expect("夹具工具必须能被 rmcp Tool 接收");
    let handler = RawResultHandler {
        tool: tool.clone(),
        result: serde_json::from_value(result).expect("夹具结果必须能被 CallToolResult 接收"),
    };
    let transport =
        crate::mcp::builtin::runtime::spawn_builtin_transport_with_handler("raw-fixture", handler);
    let crate::mcp::builtin::runtime::BuiltinTransport {
        io, server_task, ..
    } = transport;
    let service = crate::mcp::client::serve_client_auto(
        io,
        &crate::mcp::apps::McpCapabilityProfile::disabled(),
        std::time::Duration::from_secs(5),
    )
    .await
    .expect("夹具握手不得超时（同进程链路）")
    .expect("夹具握手不得失败");
    let peer = service.peer().clone();
    let pool = Arc::new(McpClientPool::new_empty());
    let manager: Arc<dyn peri_acp_types::tasks::TaskManager> =
        Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
    pool.bind_session_task_manager(session_id, &manager);
    let bridge = McpToolBridge::new(
        "raw-fixture",
        &tool,
        Arc::new(McpClientHandle {
            call_gate: Default::default(),
            name: "raw-fixture".to_string(),
            version: None,
            connected_at: None,
            protocol_version: None,
            cache_version: None,
            peer: Some(peer),
            tools: vec![tool.clone()],
            resources: vec![],
            status: ClientStatus::Connected,
            oauth_status: Default::default(),
            source: None,
            url: None,
            skills_capable: false,
        }),
    )
    .with_output_store(&pool, Some(session_id));
    let fixture =
        CurrentInvocationFixture::new(session_id, "raw_fixture", &[serde_json::json!({})]).await;
    // bridge 只持 `Weak<McpClientPool>`：pool 的强引用必须由用例持有，否则任务归属查询失败。
    (bridge, fixture, server_task, service, pool)
}

/// 夹具收尾：先关 client（断开 duplex ⇒ server 读到 EOF），再等 server task 收敛。
async fn converge_raw_result_fixture(
    mut server_task: crate::mcp::builtin::runtime::BuiltinServerTask,
    mut service: crate::mcp::client::McpServiceWrapper,
) {
    service
        .close_with_timeout(crate::mcp::builtin::runtime::BUILTIN_CONVERGE_TIMEOUT)
        .await
        .expect("client service 必须能收敛");
    let exit = server_task
        .converge(crate::mcp::builtin::runtime::BUILTIN_CONVERGE_TIMEOUT)
        .await;
    assert!(
        matches!(
            exit,
            crate::mcp::builtin::runtime::BuiltinServerExit::Quit(_)
        ),
        "builtin server task 必须在有界收敛内靠 EOF 自然退出（不得 abort）: {exit:?}"
    );
}

/// 带内失败与多模态结果必须是**正常返回值**：`isError: true` 走
/// `ToolOutcome::Reported { is_error: true }`，raw 保留 content（含图片块）/
/// structuredContent / `_meta`，模型面文本投影与改动前逐字一致。
#[tokio::test]
async fn in_band_error_returns_raw_outcome_and_keeps_multimodal_content() {
    let (bridge, fixture, transport, service, _pool) = raw_result_fixture(
        "raw-outcome-session",
        serde_json::json!({
            "content": [
                {"type": "text", "text": "boom: fixture failure"},
                {"type": "image", "data": "aW1n", "mimeType": "image/png"}
            ],
            "structuredContent": {"code": 7, "items": [1, 2]},
            "isError": true,
            "_meta": {"ui": {"domain": "fixture"}, "vendorExt": {"nested": true}}
        }),
    )
    .await;

    let output = bridge
        .invoke_output(serde_json::json!({}), fixture.context(0, "."))
        .await
        .expect("带内 isError 不得走错误路径：它必须是正常返回值");

    assert_eq!(
        output.is_error(),
        Some(true),
        "远端报告的 isError 必须作为结果事实浮出，不得推断"
    );
    let raw = output.raw().expect("MCP adapter 必须携带 raw 结果");
    assert!(raw.is_error());
    assert_eq!(
        raw.content().len(),
        2,
        "多模态 content 必须逐块保留（含图片块）: {:?}",
        raw.content()
    );
    assert_eq!(raw.content()[0]["text"], "boom: fixture failure");
    assert_eq!(raw.content()[1]["type"], "image");
    assert_eq!(
        raw.structured_content(),
        Some(&serde_json::json!({"code": 7, "items": [1, 2]})),
        "structuredContent 必须保真"
    );
    let meta = raw.meta().expect("_meta 必须保真");
    assert_eq!(
        meta.get("ui"),
        Some(&serde_json::json!({"domain": "fixture"}))
    );
    assert_eq!(
        meta.get("vendorExt"),
        Some(&serde_json::json!({"nested": true})),
        "未知扩展字段不得丢弃"
    );
    // 模型面文本投影与改动前一致（失败上下文 + 逐块投影），模型行为不回退。
    assert_eq!(
        output.text,
        "MCP 服务器 \"raw-fixture\" 工具 \"raw_fixture\" 调用失败: boom: fixture failure\n[image: image/png]"
    );
    // 文本投影路径（`BaseTool::invoke`）保持字符串语义。
    assert_eq!(
        bridge
            .invoke(serde_json::json!({}), fixture.context(0, "."))
            .await
            .expect("文本投影路径必须同样成功"),
        output.text
    );

    converge_raw_result_fixture(transport, service).await;
}

/// 成功结果同样携带 raw；`isError` 缺失即「未报告失败」，不得不从 content 文本推测。
#[tokio::test]
async fn successful_result_carries_raw_without_inferring_failure_from_text() {
    let (bridge, fixture, transport, service, _pool) = raw_result_fixture(
        "raw-success-session",
        serde_json::json!({
            "content": [{"type": "text", "text": "FileNotFound -32603 transport disconnected"}],
            "isError": false
        }),
    )
    .await;

    let output = bridge
        .invoke_output(serde_json::json!({}), fixture.context(0, "."))
        .await
        .expect("成功结果必须返回 Ok");
    assert_eq!(output.is_error(), Some(false));
    assert_eq!(
        output.text, "FileNotFound -32603 transport disconnected",
        "非失败结果的文本投影不加失败前缀（不得从文本反推失败）"
    );
    assert!(output.raw().is_some());

    converge_raw_result_fixture(transport, service).await;
}

/// 图片结果的双重投影：文本面保持 `[image: mime]`（模型可见文本不变），
/// raw 面保留结构化 image 块（展示面/ACP content 的唯一数据源）。
///
/// 这条契约让 TUI 能在不改模型文本的前提下渲染工具图片。
#[tokio::test]
async fn image_content_keeps_text_marker_and_structured_block() {
    let (bridge, fixture, transport, service, _pool) = raw_result_fixture(
        "raw-image-session",
        serde_json::json!({
            "content": [
                {"type": "text", "text": "Image read"},
                {"type": "image", "data": "aW1n", "mimeType": "image/png"}
            ]
        }),
    )
    .await;

    let output = bridge
        .invoke_output(serde_json::json!({}), fixture.context(0, "."))
        .await
        .expect("图片结果必须返回 Ok");

    assert_eq!(
        output.text, "Image read\n[image: image/png]",
        "模型可见文本保持既有的 [image: mime] 投影"
    );
    let raw = output.raw().expect("MCP adapter 必须携带 raw 结果");
    assert_eq!(raw.content().len(), 2, "结构化内容块必须逐块保留");
    assert_eq!(raw.content()[1]["type"], "image");
    assert_eq!(raw.content()[1]["mimeType"], "image/png");
    assert_eq!(raw.content()[1]["data"], "aW1n");

    converge_raw_result_fixture(transport, service).await;
}

include!("tool_bridge_test/description_budgets.rs");

// ── 调用方声明的 `defer_loading`（Peri 扩展）────────────────────────────────

/// 声明条目：只关心 direct 开关，其余字段保持缺省。
fn declared_server_config(defer_loading: Option<bool>) -> crate::mcp::config::McpServerConfig {
    crate::mcp::config::McpServerConfig {
        command: None,
        args: None,
        env: None,
        url: Some("https://declared.test/mcp".to_string()),
        headers: None,
        oauth: None,
        disabled: None,
        dynamic: false,
        subscriptions: None,
        events: None,
        defer_loading,
        system_mcp: None,
        system_mcp_tools: None,
        system_mcp_timeout: None,
        x_registry: None,
        source: None,
        workspace_path: None,
        allowed_tools: None,
    }
}

/// 连接 `alpha` 的 `lookup` 工具，并把声明写进 `pool.configs`（`initialize.rs`
/// 在真实链路上做同一件事）。
fn declared_pool(defer_loading: Option<bool>) -> Arc<McpClientPool> {
    let pool = Arc::new(McpClientPool::new_pending());
    let mut handle = (*make_disconnected_handle("alpha")).clone();
    handle.status = ClientStatus::Connected;
    handle.tools = vec![make_tool("lookup", Some("Fixture lookup"))];
    pool.clients
        .write()
        .insert("alpha".to_string(), Arc::new(handle));
    pool.configs
        .write()
        .insert("alpha".to_string(), declared_server_config(defer_loading));
    pool
}

#[test]
fn declared_defer_loading_false_promotes_every_tool_without_renaming() {
    let pool = declared_pool(Some(false));
    let bridges = super::build_typed_tool_bridges(&pool);
    assert_eq!(bridges.len(), 1);
    assert!(
        bridges[0].is_direct(),
        "defer_loading:false 的 server 的全部工具必须 direct"
    );
    assert_eq!(
        bridges[0].name(),
        "mcp__alpha__lookup",
        "direct 提升不得改用 with_system_direct 的改名路径"
    );
    assert_eq!(bridges[0].mcp_server_name(), Some("alpha"));
    assert_eq!(bridges[0].mcp_tool_name(), Some("lookup"));
    assert!(
        bridges[0].visible_to_model(),
        "direct 不绕过 model visibility"
    );

    // public builder 强制 deferred（IF-D13）：声明不影响它。
    let boxed = super::build_tool_bridges(&pool);
    assert_eq!(boxed.len(), 1);
    assert!(
        !boxed[0].is_direct(),
        "未类型化的 public builder 不参与 direct 提升"
    );
    assert_eq!(boxed[0].name(), "mcp__alpha__lookup");
}

#[test]
fn omitted_or_true_defer_loading_keeps_tools_deferred() {
    for defer_loading in [None, Some(true)] {
        let pool = declared_pool(defer_loading);
        let bridges = super::build_typed_tool_bridges(&pool);
        assert_eq!(bridges.len(), 1);
        assert!(
            !bridges[0].is_direct(),
            "省略 / true 必须保持 deferred（默认不扩大模型工具面）"
        );
        assert_eq!(bridges[0].name(), "mcp__alpha__lookup");
    }
}

// ── 会话声明的 `allowed_tools`：建桥过滤 + 调用前复核 ─────────────────────────

use peri_acp_types::mcp_tool_policy::ToolAllowlist;

fn allowlist(value: serde_json::Value) -> Arc<ToolAllowlist> {
    Arc::new(
        ToolAllowlist::parse(&value)
            .expect("policy parses")
            .expect("policy narrows"),
    )
}

fn config_with_allowlist(value: serde_json::Value) -> peri_acp_types::plugin::McpServerConfig {
    let mut config: peri_acp_types::plugin::McpServerConfig =
        serde_json::from_value(serde_json::json!({"url": "https://policy.test/mcp"}))
            .expect("config");
    config.allowed_tools = Some(allowlist(value));
    config
}

fn pool_with_handles(handles: &[(&str, Vec<Tool>)]) -> Arc<McpClientPool> {
    let pool = Arc::new(McpClientPool::new_empty());
    for (name, tools) in handles {
        pool.clients
            .write()
            .insert((*name).to_string(), connected_handle(name, tools.clone()));
    }
    pool
}

#[test]
fn policy_limits_bridges_to_admitted_names() {
    let pool = pool_with_handles(&[(
        "alpha",
        vec![make_tool("lookup", None), make_tool("secret", None)],
    )]);
    pool.configs.write().insert(
        "alpha".to_string(),
        config_with_allowlist(serde_json::json!(["lookup"])),
    );

    let bridges = super::build_typed_tool_bridges(&pool);
    assert_eq!(bridges.len(), 1);
    assert_eq!(bridges[0].name(), "mcp__alpha__lookup");
    assert_eq!(bridges[0].mcp_tool_name(), Some("lookup"));
    assert!(bridges[0].policy.is_some(), "兜底策略随 bridge 走");
}

#[test]
fn empty_policy_denies_every_tool_of_that_server_only() {
    let pool = pool_with_handles(&[
        (
            "alpha",
            vec![make_tool("lookup", None), make_tool("secret", None)],
        ),
        ("beta", vec![make_tool("lookup", None)]),
    ]);
    pool.configs.write().insert(
        "alpha".to_string(),
        config_with_allowlist(serde_json::json!([])),
    );

    let bridges = super::build_typed_tool_bridges(&pool);
    assert_eq!(bridges.len(), 1, "alpha 无工具，beta 不受影响");
    assert_eq!(bridges[0].mcp_server_name(), Some("beta"));
}

#[test]
fn policy_names_are_case_sensitive_and_do_not_use_effective_names() {
    let pool = pool_with_handles(&[("alpha", vec![make_tool("Lookup", None)])]);
    pool.configs.write().insert(
        "alpha".to_string(),
        config_with_allowlist(serde_json::json!(["lookup", "mcp__alpha__Lookup"])),
    );

    let bridges = super::build_typed_tool_bridges(&pool);
    assert!(
        bridges.is_empty(),
        "declared names must match the original wire name byte-for-byte"
    );
}

#[test]
fn same_tool_name_on_two_servers_is_scoped_to_each_declaration() {
    let pool = pool_with_handles(&[
        ("alpha", vec![make_tool("lookup", None)]),
        ("beta", vec![make_tool("lookup", None)]),
    ]);
    pool.configs.write().insert(
        "alpha".to_string(),
        config_with_allowlist(serde_json::json!(["lookup"])),
    );
    pool.configs.write().insert(
        "beta".to_string(),
        config_with_allowlist(serde_json::json!([])),
    );

    let bridges = super::build_typed_tool_bridges(&pool);
    assert_eq!(bridges.len(), 1);
    assert_eq!(bridges[0].mcp_server_name(), Some("alpha"));
}

/// 目录重建（`tools/list_changed` 后新出现的工具）仍按同一策略过滤：
/// 过滤发生在每次 build，而不是只在首次连接时。
#[test]
fn a_tool_discovered_later_is_filtered_by_the_same_policy() {
    let pool = pool_with_handles(&[("alpha", vec![make_tool("lookup", None)])]);
    pool.configs.write().insert(
        "alpha".to_string(),
        config_with_allowlist(serde_json::json!(["lookup"])),
    );
    assert_eq!(super::build_typed_tool_bridges(&pool).len(), 1);

    // 模拟 `tools/list_changed`：句柄快照被新工具替换，随后重建目录。
    pool.clients.write().insert(
        "alpha".to_string(),
        connected_handle(
            "alpha",
            vec![make_tool("lookup", None), make_tool("secret", None)],
        ),
    );
    let bridges = super::build_typed_tool_bridges(&pool);
    assert_eq!(
        bridges.len(),
        1,
        "the late tool must not slip past the policy"
    );
    assert_eq!(bridges[0].mcp_tool_name(), Some("lookup"));
}

#[test]
fn a_declaration_without_narrowing_keeps_every_bridge() {
    let pool = pool_with_handles(&[(
        "alpha",
        vec![make_tool("lookup", None), make_tool("secret", None)],
    )]);
    let mut config: peri_acp_types::plugin::McpServerConfig =
        serde_json::from_value(serde_json::json!({"url": "https://policy.test/mcp"}))
            .expect("config");
    config.allowed_tools = ToolAllowlist::parse(&serde_json::json!({}))
        .expect("parse")
        .map(Arc::new);
    pool.configs.write().insert("alpha".to_string(), config);

    assert_eq!(super::build_typed_tool_bridges(&pool).len(), 2);
}

/// 兜底复核发生在 `call_gate` 与 peer 检查之前：即使连接已撤销、控制器已关闭，
/// 被排除的工具仍返回 `PolicyDenied`（而不是 `Unavailable` / `NotConnected`）。
#[tokio::test]
async fn invoke_output_rechecks_the_policy_before_the_call_gate() {
    let tool = make_tool("secret", None);
    let handle = make_disconnected_handle("alpha");
    handle.call_gate.revoke();
    let bridge = McpToolBridge::new("alpha", &tool, handle)
        .with_tool_policy(allowlist(serde_json::json!(["lookup"])));

    let error = bridge
        .invoke(
            serde_json::json!({}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await
        .expect_err("policy must deny the target");
    let denied = error
        .downcast_ref::<ToolCallError>()
        .expect("typed ToolCallError");
    assert!(matches!(
        denied,
        ToolCallError::PolicyDenied { server, tool } if server == "alpha" && tool == "secret"
    ));
    assert!(
        error.to_string().contains("allowed_tools"),
        "错误文案必须说明是会话白名单拒绝: {error}"
    );
}

/// 准入的策略允许该名字时，兜底复核不改变既有错误（未连接仍是 `NotConnected`）。
#[tokio::test]
async fn invoke_output_keeps_the_policy_neutral_when_the_tool_is_admitted() {
    let tool = make_tool("lookup", None);
    let handle = make_disconnected_handle("alpha");
    let bridge = McpToolBridge::new("alpha", &tool, handle)
        .with_tool_policy(allowlist(serde_json::json!(["lookup"])));
    let result = bridge
        .invoke(
            serde_json::json!({}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await;
    assert!(result.unwrap_err().to_string().contains("未连接"));
}
