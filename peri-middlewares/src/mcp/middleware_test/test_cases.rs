use super::{
    client, AgentCancellationToken, Arc, BaseTool, ClientStatus, HandleToken, McpClientHandle,
    McpClientPool, McpMiddleware, McpResourceTool, McpSkillRegistry, MessageKind, MessageQueue,
    Middleware, OAuthStatus, ReminderAudience, ReminderCategory, ReminderDelivery,
    ReminderSeverity, Resource, ServerDiscoveryState, SkillMetadata, TestAgentState,
};
use crate::mcp::middleware::MCP_TOOL_USAGE_HINT;

const EXPECTED_SELF_UPDATE_HINT: &str = r#"MCP 自助更新：可修改工作区 `.mcp.json` 或全局 `~/.peri/.mcp.json`（工作区覆盖全局），再用 ToolSearch 找到 deferred 工具 DiscoverMCP，调用 {"method":"update","params":{"server":"<name>"}} 刷新当前会话的该实例；未运行会直接启动，仅影响当前会话，失败保持失败态，修正后可重试。"#;

pub(super) fn owned_discovery_pool() -> (crate::mcp::McpTaskOwner, Arc<McpClientPool>) {
    let (owner, spawner) = crate::mcp::McpTaskOwner::new();
    let mut pool = McpClientPool::new_empty();
    pool.task_spawner = spawner;
    (owner, Arc::new(pool))
}

#[test]
pub(super) fn test_name_returns_mcp_middleware() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    let mw = McpMiddleware::new(pool);
    let name = <McpMiddleware as Middleware>::name(&mw);
    assert_eq!(name, "McpMiddleware");
}

#[test]
pub(super) fn test_collect_tools_empty_pool() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    let mw = McpMiddleware::new(pool);
    let tools = <McpMiddleware as Middleware>::collect_tools(&mw, "/tmp");
    // Resource reader 与 DiscoverMCP 都是 deferred capability；即使初始为空也注册，
    // 使 session-local projected pool 后续 ready 的 resources 可在同一会话使用。
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[0].name(), "ReadContextArchive");
    assert!(tools[0].is_direct(), "当前会话原文回查可直接调用");
    assert!(matches!(
        tools[0].context_retention(),
        peri_agent::tools::ContextRetention::ArchiveRead
    ));
    assert_eq!(tools[1].name(), "mcp_read_resource");
    assert_eq!(tools[2].name(), "DiscoverMCP");
    assert!(!tools[1].is_direct());
    assert!(!tools[2].is_direct());
}

// ─── connection_summary：首轮概览 ───────────────────────────────────────

/// 空池（无任何服务器配置）→ None（零噪音）
#[test]
pub(super) fn test_overview_empty_pool_returns_none() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    let mw = McpMiddleware::new(pool);
    assert!(mw.overview_text().is_none());
}

/// 每个启用 McpMiddleware 的会话都能发现自助更新路径与边界。
#[test]
pub(super) fn hint_mentions_paths_update_tool_and_limits() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    pool.clients
        .write()
        .insert("github".to_string(), make_connected_handle("github", 1));
    let mw = McpMiddleware::new(pool);
    let text = mw.overview_text().expect("非空池应生成概览");
    assert!(
        text.ends_with(EXPECTED_SELF_UPDATE_HINT),
        "概览末尾必须追加自助更新提示: {text}"
    );
    assert_eq!(
        crate::mcp::middleware::mcp_middleware::MCP_SELF_UPDATE_HINT,
        EXPECTED_SELF_UPDATE_HINT,
        "MCP_SELF_UPDATE_HINT 文案必须与计划逐字一致"
    );
    for needle in [
        "`.mcp.json`",
        "`~/.peri/.mcp.json`",
        "工作区覆盖全局",
        "DiscoverMCP",
        r#""method":"update""#,
        r#""server":"<name>""#,
        "当前会话",
        "未运行会直接启动",
        "失败保持失败态",
        "修正后可重试",
    ] {
        assert!(
            EXPECTED_SELF_UPDATE_HINT.contains(needle),
            "提示缺少 {needle}: {EXPECTED_SELF_UPDATE_HINT}"
        );
    }
}

/// 空池时首轮仍注入自助更新提示（summary 固定为「MCP 自助更新」）。
#[test]
fn connection_summary_empty_pool_still_mentions_update() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    let mw = McpMiddleware::new(pool);
    let message = peri_agent::middleware::capabilities::SystemMcp::connection_summary(&mw)
        .expect("connection_summary 不应失败")
        .expect("空池也必须产生自助更新提示");
    let reminder = match &message.payload {
        peri_agent::session::QueuedPayload::SystemReminder(reminder) => reminder.as_reminder(),
        other => panic!("expected canonical reminder, got {other:?}"),
    };
    assert_eq!(reminder.body, EXPECTED_SELF_UPDATE_HINT);
    assert_eq!(reminder.summary.as_deref(), Some("MCP 自助更新"));
    assert_eq!(reminder.category, ReminderCategory::Capability);
    assert!(reminder.body.contains("DiscoverMCP"));
}

pub(super) fn make_connected_handle(name: &str, tools: usize) -> Arc<McpClientHandle> {
    Arc::new(McpClientHandle {
        call_gate: Default::default(),
        name: name.to_string(),
        version: None,
        connected_at: None,
        protocol_version: None,
        cache_version: None,
        peer: None,
        tools: (0..tools).map(|_| rmcp::model::Tool::default()).collect(),
        resources: vec![],
        status: ClientStatus::Connected,
        oauth_status: OAuthStatus::default(),
        source: None,
        url: None,
        skills_capable: false,
    })
}

/// 混合状态概览：connected 带工具数、failed 带错误、disabled 计数
#[test]
pub(super) fn test_overview_mixed_statuses() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    pool.clients
        .write()
        .insert("github".to_string(), make_connected_handle("github", 1));
    pool.clients.write().insert(
        "chrome".to_string(),
        Arc::new(McpClientHandle {
            call_gate: Default::default(),
            name: "chrome".to_string(),
            version: None,
            connected_at: None,
            protocol_version: None,
            cache_version: None,
            peer: None,
            tools: vec![],
            resources: vec![],
            status: ClientStatus::Failed("transport closed".to_string()),
            oauth_status: OAuthStatus::default(),
            source: None,
            url: None,
            skills_capable: false,
        }),
    );
    pool.clients.write().insert(
        "legacy".to_string(),
        Arc::new(McpClientHandle {
            call_gate: Default::default(),
            name: "legacy".to_string(),
            version: None,
            connected_at: None,
            protocol_version: None,
            cache_version: None,
            peer: None,
            tools: vec![],
            resources: vec![],
            status: ClientStatus::Disabled,
            oauth_status: OAuthStatus::default(),
            source: None,
            url: None,
            skills_capable: false,
        }),
    );
    let mw = McpMiddleware::new(pool);
    let text = mw.overview_text().expect("非空池应生成概览");
    assert!(
        text.contains("MCP: 1 connected, 1 failed, 1 disabled"),
        "概览汇总行: {text}"
    );
    assert!(
        text.contains("- github (connected, 1 tools)"),
        "connected 行: {text}"
    );
    assert!(
        text.contains("- chrome (failed: transport closed)"),
        "failed 行带错误: {text}"
    );
    assert!(text.contains("- legacy (disabled)"), "disabled 行: {text}");
    assert!(text.contains("tool search"), "应提示 tool search 用法");
    assert!(!text.contains("resources"), "概览不含资源信息: {text}");
    assert_eq!(
        text.lines().skip(1).take(3).collect::<Vec<_>>(),
        [
            "- chrome (failed: transport closed)",
            "- github (connected, 1 tools)",
            "- legacy (disabled)",
        ],
    );
}

#[test]
pub(super) fn prompt_server_sets_have_stable_order_without_reordering_server_resources() {
    let canonical_names = [
        "artifact",
        "cron",
        "monitor",
        "web",
        "workflow",
        "workspace",
    ];
    let expected_resources = canonical_names
        .iter()
        .map(|name| {
            format!("- server \"{name}\": fixture://{name}/z, fixture://{name}/a (2 resources)")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let expected_overview = format!(
        "MCP: 6 connected, 0 failed, 0 disabled\n{}\n\n{MCP_TOOL_USAGE_HINT}\n\n{EXPECTED_SELF_UPDATE_HINT}",
        canonical_names
            .iter()
            .map(|name| format!("- {name} (connected, 1 tools)"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    for insertion_order in [
        [
            "workflow",
            "workspace",
            "web",
            "monitor",
            "artifact",
            "cron",
        ],
        [
            "cron",
            "artifact",
            "monitor",
            "web",
            "workspace",
            "workflow",
        ],
    ] {
        let (_mcp_owner, pool) = owned_discovery_pool();
        for name in insertion_order {
            let mut handle = make_connected_handle(name, 1);
            Arc::get_mut(&mut handle).unwrap().resources = ["z", "a"]
                .iter()
                .map(|suffix| {
                    rmcp::model::Resource::new(format!("fixture://{name}/{suffix}"), *suffix)
                })
                .collect();
            pool.clients.write().insert(name.into(), handle);
        }
        let tool = McpResourceTool::new(Arc::clone(&pool), Arc::new(McpSkillRegistry::new()));
        assert_eq!(
            tool.description(),
            format!(
                "Read a resource from an MCP server. Available resources:\n{expected_resources}"
            ),
        );
        assert_eq!(
            McpMiddleware::new(pool).overview_text().unwrap(),
            expected_overview
        );
    }
}

// ─── record_status_change：状态变化统一出口 ──────────────────────────────────

/// 初始化前（initialized=false）：状态变化不产生通知（首 turn 概览覆盖）
#[test]
pub(super) fn test_record_change_before_initialized_is_silent() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    pool.clients
        .write()
        .insert("github".to_string(), make_connected_handle("github", 3));
    pool.record_status_change("github", Some(&ClientStatus::Disconnected));
    assert!(
        pool.drain_pending_changes().is_empty(),
        "初始化前不应有通知"
    );
}

/// 初始化后：Connected→Failed 产生"名字 + 错误"通知，恰好一次
#[test]
pub(super) fn test_record_change_after_initialized_notifies_once() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    pool.mark_initialized();
    pool.clients
        .write()
        .insert("chrome".to_string(), make_connected_handle("chrome", 0));
    pool.record_status_change("chrome", Some(&ClientStatus::Connected));
    assert!(pool.drain_pending_changes().is_empty(), "同值变化不应通知");

    // 变化：Connected → Failed
    if let Some(h) = pool.clients.write().get_mut("chrome") {
        Arc::make_mut(h).status = ClientStatus::Failed("boom".to_string());
    }
    pool.record_status_change("chrome", Some(&ClientStatus::Connected));
    let changes = pool.drain_pending_changes();
    assert_eq!(changes.len(), 1);
    assert!(
        changes[0].contains("chrome failed: boom"),
        "失败报名字+错误: {}",
        changes[0]
    );

    // drain 恰好一次：再次 drain 为空
    assert!(pool.drain_pending_changes().is_empty());
}

/// 上线通知带工具数（status_change_text 格式）
#[test]
pub(super) fn test_status_change_text_formats() {
    assert_eq!(
        client::status_change_text("github", &ClientStatus::Connected, 23),
        "MCP: github connected (23 tools)"
    );
    assert_eq!(
        client::status_change_text("chrome", &ClientStatus::Failed("x".to_string()), 0),
        "MCP: chrome failed: x"
    );
    assert_eq!(
        client::status_change_text("legacy", &ClientStatus::Disconnected, 0),
        "MCP: legacy disconnected"
    );
}

/// 旧状态不存在（首次插入）不通知
#[test]
pub(super) fn test_record_change_without_old_is_silent() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    pool.mark_initialized();
    pool.clients
        .write()
        .insert("github".to_string(), make_connected_handle("github", 1));
    pool.record_status_change("github", None);
    assert!(pool.drain_pending_changes().is_empty());
}

// ─── before_model：drain 缓冲 → Info 消息推送 ───────────────────────────────

/// 可测试的 MiddlewareState：仅暴露 v2_queue（before_model 只用到它）
pub(super) struct TestMiddlewareState {
    pub(super) queue: MessageQueue,
}

impl TestMiddlewareState {
    pub(super) fn new() -> Self {
        Self {
            queue: MessageQueue::new(),
        }
    }
}

impl peri_agent::middleware::state::MiddlewareState for TestMiddlewareState {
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
    fn v2_queue(&self) -> &MessageQueue {
        &self.queue
    }
}

/// before_model：有缓冲变化时 push Info（SystemInjected source）；空缓冲无操作
#[test]
pub(super) fn test_before_model_pushes_info_messages() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    pool.mark_initialized();
    let mw = McpMiddleware::new(Arc::clone(&pool));
    let state = TestMiddlewareState::new();

    // 空缓冲：无消息
    futures::executor::block_on(mw.push_status_changes(&state));
    assert!(state.queue.drain_all_sync().is_empty(), "空缓冲不应推送");

    // 两条变化 + 首条附 tool search 提示
    pool.clients
        .write()
        .insert("github".to_string(), make_connected_handle("github", 2));
    pool.record_status_change("github", Some(&ClientStatus::Disconnected));
    if let Some(h) = pool.clients.write().get_mut("github") {
        Arc::make_mut(h).status = ClientStatus::Failed("boom".to_string());
    }
    pool.record_status_change("github", Some(&ClientStatus::Connected));

    futures::executor::block_on(mw.push_status_changes(&state));
    let drained = state.queue.drain_all_sync();
    let texts: Vec<String> = drained
        .iter()
        .map(|m| match &m.payload {
            peri_agent::session::QueuedPayload::SystemReminder(reminder) => {
                reminder.as_reminder().body.clone()
            }
            other => panic!("expected canonical reminder, got {other:?}"),
        })
        .collect();
    assert_eq!(texts.len(), 3, "提示 + 2 条变化: {texts:?}");
    assert!(
        texts[0].contains("tool search"),
        "首条应附 tool search 提示: {}",
        texts[0]
    );
    assert!(
        texts[1].contains("github connected (2 tools)"),
        "上线行: {}",
        texts[1]
    );
    assert!(
        texts[2].contains("github failed: boom"),
        "失败行: {}",
        texts[2]
    );

    // 缓冲已 drain：再次调用无操作
    futures::executor::block_on(mw.push_status_changes(&state));
    assert!(state.queue.drain_all_sync().is_empty(), "缓冲恰好一次");

    // 队列内消息均为 canonical Info + Lifecycle/MCP mapping
    for msg in &drained {
        assert_eq!(msg.kind, MessageKind::Info, "必须为 Info（不唤醒循环）");
        assert!(
            matches!(
                msg.source,
                peri_agent::session::MessageSource::SystemInjected
            ),
            "source 应为 SystemInjected"
        );
        let reminder = match &msg.payload {
            peri_agent::session::QueuedPayload::SystemReminder(reminder) => reminder.as_reminder(),
            other => panic!("expected canonical reminder, got {other:?}"),
        };
        assert_eq!(reminder.category, ReminderCategory::Lifecycle);
        assert_eq!(reminder.source.0, "mcp");
        assert_eq!(reminder.kind, "connection_status_changed");
        assert_eq!(reminder.delivery, ReminderDelivery::Configurable);
        assert!(reminder.audiences.contains(ReminderAudience::Model));
    }
}

/// before_model：自定义通知以 Diagnostic / Info、仅 TUI + 诊断受众投递；
/// 没有连接状态变化时也必须 drain（不与 `pending_changes` 的早退耦合）。
#[test]
pub(super) fn test_before_model_pushes_custom_notification_info_reminder() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    let mw = McpMiddleware::new(Arc::clone(&pool));
    let state = TestMiddlewareState::new();

    pool.record_custom_notification(
        "showcase",
        "demo/task-status",
        Some(&serde_json::json!({"runId": "run-1", "status": "started"})),
    );

    futures::executor::block_on(mw.push_status_changes(&state));
    let drained = state.queue.drain_all_sync();
    assert_eq!(drained.len(), 1, "无连接状态变化时通知仍须投递");
    let message = &drained[0];
    assert_eq!(message.kind, MessageKind::Info, "Info 不唤醒会话");
    assert!(!message.kind.wakes_up());
    assert!(matches!(
        message.source,
        peri_agent::session::MessageSource::SystemInjected
    ));
    let reminder = match &message.payload {
        peri_agent::session::QueuedPayload::SystemReminder(reminder) => reminder.as_reminder(),
        other => panic!("expected canonical reminder, got {other:?}"),
    };
    assert_eq!(reminder.category, ReminderCategory::Diagnostic);
    assert_eq!(reminder.source.0, "mcp");
    assert_eq!(reminder.kind, "custom_notification");
    assert_eq!(reminder.severity, ReminderSeverity::Info);
    assert_eq!(reminder.delivery, ReminderDelivery::Configurable);
    assert!(reminder.audiences.contains(ReminderAudience::Tui));
    assert!(reminder.audiences.contains(ReminderAudience::Diagnostics));
    assert!(
        !reminder.audiences.contains(ReminderAudience::Model),
        "server 自由文本不得进入模型上下文"
    );
    assert_eq!(reminder.metadata["server"], "showcase");
    assert_eq!(reminder.metadata["method"], "demo/task-status");
    assert!(reminder.body.contains("run-1"));

    futures::executor::block_on(mw.push_status_changes(&state));
    assert!(
        state.queue.drain_all_sync().is_empty(),
        "缓冲恰好 drain 一次"
    );
}

/// 同一会话实例：tool search 提示仅首条附带
#[test]
pub(super) fn test_tool_search_hint_once_per_instance() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    pool.mark_initialized();
    let mw = McpMiddleware::new(Arc::clone(&pool));
    let state = TestMiddlewareState::new();

    for round in 0..2 {
        pool.clients
            .write()
            .insert("github".to_string(), make_connected_handle("github", 1));
        pool.record_status_change("github", Some(&ClientStatus::Disconnected));
        futures::executor::block_on(mw.push_status_changes(&state));
        let texts: Vec<String> = state
            .queue
            .drain_all_sync()
            .iter()
            .map(|m| match &m.payload {
                peri_agent::session::QueuedPayload::SystemReminder(reminder) => {
                    reminder.as_reminder().body.clone()
                }
                other => panic!("expected canonical reminder, got {other:?}"),
            })
            .collect();
        let hint_count = texts.iter().filter(|t| t.contains("tool search")).count();
        assert_eq!(
            hint_count,
            if round == 0 { 1 } else { 0 },
            "第 {} 轮提示次数: {texts:?}",
            round + 1
        );
    }
}

pub(super) fn insert_skill_handle(
    pool: &McpClientPool,
    name: &str,
    resources: Vec<Resource>,
) -> Arc<McpClientHandle> {
    let (client_io, server_io) = tokio::io::duplex(8192);
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (reader, mut writer) = tokio::io::split(server_io);
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            if let Some(id) = request.get("id") {
                let result = match request["method"].as_str().unwrap() {
                    "skills/list" => serde_json::json!({"skills": []}),
                    "resources/templates/list" => serde_json::json!({"resourceTemplates": []}),
                    method => panic!("unexpected empty skill fixture request: {method}"),
                };
                let reply = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
                writer
                    .write_all(serde_json::to_string(&reply).unwrap().as_bytes())
                    .await
                    .unwrap();
                writer.write_all(b"\n").await.unwrap();
            }
        }
    });
    let running = rmcp::service::serve_directly::<rmcp::RoleClient, _, _, _, _>(
        crate::mcp::client::PeriClientHandler::new(
            rmcp::model::InitializeRequestParams::new(
                rmcp::model::ClientCapabilities::default(),
                rmcp::model::Implementation::from_build_env(),
            ),
            None,
            None,
        ),
        client_io,
        None::<rmcp::model::ServerPeerInfo>,
    );
    let service = crate::mcp::client::McpServiceWrapper::Default(running);
    let service = pool.retain_service(service);
    let peer = service.peer().clone();
    peer.set_peer_info(rmcp::model::ServerPeerInfo::new(
        rmcp::model::ProtocolVersion::default(),
        rmcp::model::ServerCapabilities::default(),
    ));
    pool.services.lock().insert(name.to_string(), service);
    let handle = Arc::new(McpClientHandle {
        call_gate: Default::default(),
        name: name.to_string(),
        version: None,
        connected_at: None,
        protocol_version: None,
        cache_version: None,
        peer: Some(peer),
        tools: vec![],
        resources,
        status: ClientStatus::Connected,
        oauth_status: OAuthStatus::default(),
        source: None,
        url: None,
        skills_capable: true,
    });
    pool.clients
        .write()
        .insert(name.to_string(), Arc::clone(&handle));
    handle
}

/// 轮询等待真实空清单 peer 的发现任务完成。
pub(super) async fn wait_discovered(reg: &McpSkillRegistry, server: &str) {
    for _ in 0..200 {
        if matches!(
            reg.discovery_state(server),
            Some(ServerDiscoveryState::Discovered { .. })
        ) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("等待 Discovered 超时: {:?}", reg.discovery_state(server));
}

/// 投影 → Started 置位；同 handle 第二轮不重复 spawn；真实空清单任务完成后
/// 变 Discovered{[]}；全程 state 无消息推送（验收 13 半边）。
#[tokio::test]
pub(super) async fn before_reason_catalog_marks_started_then_completes_silently() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    let handle = insert_skill_handle(
        &pool,
        "srv",
        vec![Resource::new("skill://demo/SKILL.md", "d")],
    );
    let reg = Arc::new(McpSkillRegistry::new());
    let mw = McpMiddleware::new(Arc::clone(&pool))
        .with_skill_discovery(Some(Arc::clone(&reg)), AgentCancellationToken::new());
    let mut state = TestAgentState::new("/tmp");

    // 第一轮：同步置 Started（同 handle）
    Middleware::before_reason_catalog(&mw, &mut state)
        .await
        .unwrap();
    let token: HandleToken = handle.clone();
    match reg.discovery_state("srv") {
        Some(ServerDiscoveryState::Started { handle: h }) => {
            assert!(Arc::ptr_eq(&h, &token), "Started 应持 pool 中的 handle");
        }
        other => panic!("应 Started: {other:?}"),
    }
    assert_eq!(
        state.messages().len(),
        0,
        "before_reason_catalog 静默（验收 13）"
    );

    // 第二轮（current_thread runtime：spawn 任务尚未被调度，投影仍见 Started）：
    // 不重复 spawn——状态仍 Started 且 handle 不变
    Middleware::before_reason_catalog(&mw, &mut state)
        .await
        .unwrap();
    match reg.discovery_state("srv") {
        Some(ServerDiscoveryState::Started { handle: h }) => {
            assert!(
                Arc::ptr_eq(&h, &token),
                "不重复 spawn：仍 Started 同 handle"
            );
        }
        other => panic!("应仍 Started: {other:?}"),
    }
    assert_eq!(state.messages().len(), 0);

    // 真实 peer 返回 skills:[] → 发现任务完成后 Discovered{[]}
    wait_discovered(&reg, "srv").await;
    match reg.discovery_state("srv") {
        Some(ServerDiscoveryState::Discovered { entries, .. }) => {
            assert!(entries.is_empty(), "真实 peer 返回合法空清单");
        }
        other => panic!("应 Discovered(空): {other:?}"),
    }
    assert_eq!(state.messages().len(), 0, "发现完成仍静默");
}

/// 断连：pool 条目移除 → before_reason_catalog 投影移除 registry 条目并触发
/// on_change（恰好一次）。
#[tokio::test]
pub(super) async fn before_reason_catalog_disconnect_removes_entry_and_fires_on_change() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    insert_skill_handle(&pool, "srv", vec![]);
    let reg = Arc::new(McpSkillRegistry::new());
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cb_counter = Arc::clone(&counter);
    reg.set_on_change(Some(Arc::new(move || {
        cb_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })));
    let mw = McpMiddleware::new(Arc::clone(&pool))
        .with_skill_discovery(Some(Arc::clone(&reg)), AgentCancellationToken::new());
    let mut state = TestAgentState::new("/tmp");

    Middleware::before_reason_catalog(&mw, &mut state)
        .await
        .unwrap();
    assert!(reg.discovery_state("srv").is_some(), "首轮投影应置位");
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 断连：移除 pool 条目 → 投影清理 registry
    pool.clients.write().remove("srv");
    Middleware::before_reason_catalog(&mw, &mut state)
        .await
        .unwrap();
    assert!(
        reg.discovery_state("srv").is_none(),
        "断连后 registry 条目应移除"
    );
    assert_eq!(
        counter.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "断连移除应触发 on_change 恰一次"
    );
    assert_eq!(state.messages().len(), 0, "断连清理静默");
}

/// 旧任务尚未调度时立即换代：显式断连或直接替换均独立发现，停止会 join 全部代次。
#[tokio::test]
pub(super) async fn before_reason_catalog_reconnect_new_handle_rescans() {
    for observe_disconnect in [false, true] {
        let (mut owner, pool) = owned_discovery_pool();
        let reg = Arc::new(McpSkillRegistry::new());
        let mw = McpMiddleware::new(Arc::clone(&pool))
            .with_skill_discovery(Some(Arc::clone(&reg)), AgentCancellationToken::new());
        let mut state = TestAgentState::new("/tmp");

        let h1 = insert_skill_handle(&pool, "srv", vec![]);
        Middleware::before_reason_catalog(&mw, &mut state)
            .await
            .unwrap();
        let h1_token: HandleToken = h1.clone();
        match reg.discovery_state("srv") {
            Some(ServerDiscoveryState::Started { handle }) => {
                assert!(Arc::ptr_eq(&handle, &h1_token));
            }
            other => panic!("应 Started: {other:?}"),
        }
        assert_eq!(owner.active_count(), 1);

        if observe_disconnect {
            pool.clients.write().remove("srv");
            Middleware::before_reason_catalog(&mw, &mut state)
                .await
                .unwrap();
            assert!(reg.discovery_state("srv").is_none());
        }

        // 本测试运行于 current_thread；上述钩子没有让出执行权，旧任务尚未
        // 首次 poll。新代不能依赖旧任务完成、轮询重试或时间延迟才能注册。
        let h2 = insert_skill_handle(&pool, "srv", vec![]);
        Middleware::before_reason_catalog(&mw, &mut state)
            .await
            .unwrap();
        let h2_token: HandleToken = h2.clone();
        match reg.discovery_state("srv") {
            Some(ServerDiscoveryState::Started { handle }) => {
                assert!(Arc::ptr_eq(&handle, &h2_token), "重连后应持新 handle");
                assert!(!Arc::ptr_eq(&handle, &h1_token));
            }
            other => panic!("应重新 Started: {other:?}"),
        }
        assert_eq!(owner.active_count(), 2, "两代发现任务均由 owner 持有");

        reg.mark_discovery_completed(
            "srv",
            h1_token,
            vec![SkillMetadata {
                name: "mcp__srv__stale".into(),
                ..SkillMetadata::default()
            }],
        );
        assert!(matches!(reg.discovery_state("srv"),
            Some(ServerDiscoveryState::Started { handle }) if Arc::ptr_eq(&handle, &h2_token)));
        assert!(reg.all_skills().is_empty(), "旧代回写不得发布陈旧技能");
        assert_eq!(state.messages().len(), 0);

        pool.close_server_connection("srv", true).await.unwrap();
        assert_eq!(
            owner.active_count(),
            0,
            "停止必须 join 该 server 的全部代次"
        );
        assert!(reg.discovery_state("srv").is_none());
        pool.begin_shutdown();
        owner.begin_shutdown();
        owner.shutdown().await;
        assert!(pool.shutdown().await.is_complete());
    }
}

/// cancel token 已触发 → before_reason_catalog 零动作（不投影、不置位）。
#[tokio::test]
pub(super) async fn before_reason_catalog_cancelled_token_noop() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    insert_skill_handle(&pool, "srv", vec![]);
    let reg = Arc::new(McpSkillRegistry::new());
    let cancel = AgentCancellationToken::new();
    cancel.cancel();
    let mw =
        McpMiddleware::new(Arc::clone(&pool)).with_skill_discovery(Some(Arc::clone(&reg)), cancel);
    let mut state = TestAgentState::new("/tmp");

    Middleware::before_reason_catalog(&mw, &mut state)
        .await
        .unwrap();
    assert!(
        reg.discovery_state("srv").is_none(),
        "cancel 已触发不应置位"
    );
    assert_eq!(state.messages().len(), 0);
}

/// registry 未装配（默认 new()）→ before_reason_catalog 直接返回（无发现行为）。
#[tokio::test]
pub(super) async fn before_reason_catalog_without_registry_noop() {
    let (_mcp_owner, pool) = owned_discovery_pool();
    insert_skill_handle(&pool, "srv", vec![]);
    let mw = McpMiddleware::new(pool);
    let mut state = TestAgentState::new("/tmp");
    Middleware::before_reason_catalog(&mw, &mut state)
        .await
        .unwrap();
    assert_eq!(state.messages().len(), 0);
}

// ─── F11/W5：DiscoverMCP 的 agent 投影随链槽关闭位（真实线路，管道级差分） ──────

/// 经生产管道入口取 DiscoverMCP 工具（`McpMiddleware::collect_tools`，不是直接
/// 构造工具）：关闭位只有经这条路径才会落到 `DiscoverMCPTool` 的 agent registry。
pub(super) fn discover_tool_from(
    mw: &McpMiddleware,
    cwd: &str,
) -> Box<dyn peri_agent::tools::BaseTool> {
    let mut tools = <McpMiddleware as Middleware>::collect_tools(mw, cwd);
    let index = match tools.iter().position(|tool| tool.name() == "DiscoverMCP") {
        Some(index) => index,
        None => panic!(
            "collect_tools 必须提供 DiscoverMCP: {:?}",
            tools.iter().map(|tool| tool.name()).collect::<Vec<_>>()
        ),
    };
    tools.remove(index)
}

/// 调用 DiscoverMCP 的 JSON-RPC 风格接口（与 `discover_tool_test.rs` 的 invoke 同口径）。
pub(super) async fn discover_invoke(
    tool: &dyn peri_agent::tools::BaseTool,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    use peri_agent::tools::ToolContext;
    let raw = tool
        .invoke(
            serde_json::json!({ "method": method, "params": params }),
            ToolContext::new(&[], "/tmp"),
        )
        .await
        .expect("invoke 恒 Ok");
    serde_json::from_str(&raw).expect("invoke 输出应为合法 JSON")
}

/// F11/W5 管道级差分：`McpMiddleware::collect_tools` 产出的 DiscoverMCP 的 agent
/// 投影必须与 `SubAgentMiddleware` 链槽关闭位同源（装配面把同一份
/// `meta_harness_disabled` 派生进 `with_sub_agent_face_closed`）。
///
/// - 关闭 ⇒ 本地 agent **不出现**：`list` 的 agents 域为空（无裸名 id），且
///   `search` 不产生 `type: "agent"` 条目、无 `mcp__workspace__*` 远端投影
///   （F8：宿主绑定的 builtin workspace 句柄不得被投影成远端来源）；
/// - 正对照（同一池、同一份磁盘定义，只差关闭位）⇒ 裸名 id 出现——证明真实
///   `workspace` 资源面确实搭上了线路，关闭用例不是「夹具根本没接线」的假绿。
#[tokio::test]
pub(super) async fn discover_mcp_agent_face_follows_sub_agent_face_closed_bit() {
    use crate::mcp::agent_face_fixture::AgentFaceFixture;

    /// 本地 agent 标识（`.claude/agents/<id>.md` 的 id 段 = 裸名）。
    const LOCAL_AGENT: &str = "pipeline-probe-agent";
    /// 会话标识：绑定后按 ACP 归属过滤（夹具句柄无归属 ⇒ 本会话可见）。
    const SESSION: &str = "pipeline-face-closed";

    let dir = tempfile::tempdir().unwrap();
    let agents_dir = dir.path().join(".claude").join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join(format!("{LOCAL_AGENT}.md")),
        format!("---\nname: {LOCAL_AGENT}\ndescription: Pipeline face probe\n---\n\nProbe.\n"),
    )
    .unwrap();
    // 夹具在 `connect` 时快照 `resources/list`，定义必须先落盘。
    let fixture = AgentFaceFixture::connect(dir.path()).await;
    let cwd = dir.path().to_string_lossy().into_owned();
    let list_agents = serde_json::json!({ "server": "workspace", "domain": "agents" });

    // ── 关闭位（= `meta_harness_disabled` 含 `SUB_AGENT_FACE_CLOSED_KEY`） ──
    let closed = McpMiddleware::new(Arc::clone(&fixture.pool))
        .with_session_id(SESSION)
        .with_sub_agent_face_closed(true);
    let closed_tool = discover_tool_from(&closed, &cwd);
    assert_eq!(
        discover_invoke(&*closed_tool, "list", list_agents.clone()).await,
        serde_json::json!([]),
        "关闭位 ⇒ DiscoverMCP 不得列出任何本地 agent"
    );
    let closed_hits = discover_invoke(
        &*closed_tool,
        "search",
        serde_json::json!({ "query": LOCAL_AGENT }),
    )
    .await;
    assert!(
        !closed_hits
            .as_array()
            .expect("search 应返回数组")
            .iter()
            .any(|entry| entry["type"] == "agent"),
        "关闭位 ⇒ search 不得命中本地 agent（裸名/远端投影皆无）: {closed_hits}"
    );
    assert!(
        !closed_hits.to_string().contains("mcp__workspace__"),
        "关闭位 ⇒ 不得把本地来源投影成远端 agent（F8）: {closed_hits}"
    );

    // ── 正对照：同一个池、同一份磁盘定义，只差关闭位 ──
    let open = McpMiddleware::new(Arc::clone(&fixture.pool))
        .with_session_id(SESSION)
        .with_sub_agent_face_closed(false);
    let open_tool = discover_tool_from(&open, &cwd);
    let open_agents = discover_invoke(&*open_tool, "list", list_agents).await;
    let open_ids: Vec<&str> = open_agents
        .as_array()
        .expect("list 应返回数组")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        open_ids.contains(&LOCAL_AGENT),
        "正对照：不关闭时必须命中本地 agent（否则关闭用例是假绿）: {open_ids:?}"
    );
    assert!(
        !open_ids.contains(&format!("mcp__workspace__{LOCAL_AGENT}").as_str()),
        "本地来源的 id 保持裸名（F8：builtin workspace 不投影为远端）: {open_ids:?}"
    );
    let open_hits = discover_invoke(
        &*open_tool,
        "search",
        serde_json::json!({ "query": LOCAL_AGENT }),
    )
    .await;
    let open_agent = open_hits
        .as_array()
        .expect("search 应返回数组")
        .iter()
        .find(|entry| entry["type"] == "agent")
        .unwrap_or_else(|| panic!("正对照：search 必须命中 agent 条目: {open_hits}"));
    assert_eq!(open_agent["id"], LOCAL_AGENT, "本地 id 保持裸名");
    assert_eq!(
        open_agent["server"], "workspace",
        "origin = 宿主绑定的实例名"
    );
}
