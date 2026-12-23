use super::*;
use crate::mcp::{builtin::context::BuiltinInstanceContext, McpInitStatus, McpTaskOwner};
use peri_acp_types::ports::McpPoolPort;
use peri_agent::tools::{BaseTool, ToolContext};
use serde_json::{json, Value};

fn example() -> BoardStdio {
    BoardStdio {
        binary: std::env::temp_dir().join("vb"),
        dir: std::env::temp_dir().join("my project"),
        profile: "peri".into(),
    }
}

#[test]
fn private_lease_tools_are_not_model_tools() {
    let mut config = McpConfigFile::default();
    let input = example();
    inject(&mut config, Some(&input)).unwrap();
    let server = &config.mcp_servers["board"];
    assert_eq!(server.command.as_deref(), input.binary.to_str());
    assert_eq!(
        server.args.as_ref().unwrap(),
        &[
            "mcp",
            "--stdio",
            "--dir",
            input.dir.to_str().unwrap(),
            "--profile",
            "peri"
        ]
    );
    assert!(server.url.is_none());
    let policy = server.allowed_tools.as_ref().unwrap();
    assert!(BOARD_MODEL_TOOLS.iter().all(|name| policy.admits(name)));
    assert!(HOST_TOOLS.iter().all(|name| !policy.admits(name)));
    assert!(!policy.admits("future_host_only_command"));
    let decoded: McpServerConfig =
        serde_json::from_value(serde_json::to_value(server).unwrap()).unwrap();
    assert_eq!(decoded.source, None);
}

#[test]
fn reject_name_takeover_and_path_search() {
    for name in ["board", "BOARD"] {
        let mut config = McpConfigFile::default();
        config.mcp_servers.insert(
            name.to_owned(),
            serde_json::from_value(json!({"url":"https://example.invalid"})).unwrap(),
        );
        assert!(inject(&mut config, Some(&example())).is_err());
        assert!(inject(&mut config, None).is_err());
    }
    let mut input = example();
    input.binary = "vb".into();
    assert!(inject(&mut McpConfigFile::default(), Some(&input)).is_err());
}

#[test]
fn late_remote_workspace_suppresses_the_local_process() {
    let mut config = McpConfigFile::default();
    config.mcp_servers.insert(
        "workspace".to_owned(),
        serde_json::from_value(json!({"url":"https://example.invalid"})).unwrap(),
    );
    inject(&mut config, Some(&example())).unwrap();
    assert!(!config.mcp_servers.contains_key("board"));
}

#[test]
fn reject_missing_and_ambiguous_tools() {
    let mut tools: Vec<_> = BOARD_MODEL_TOOLS
        .iter()
        .chain(HOST_TOOLS)
        .map(|&name| Tool::new(name, "tool", serde_json::Map::new()))
        .collect();
    assert!(compatible(&tools));
    tools.push(tools[0].clone());
    assert!(!compatible(&tools));
    tools.truncate(tools.len() - 2);
    assert!(!compatible(&tools));
}

#[tokio::test]
async fn board_preflight_errors_leave_session_idle() {
    // Borrow a connected peer. Both errors must occur before any wire call.
    let root = tempfile::tempdir().unwrap();
    let fixture = crate::mcp::agent_face_fixture::AgentFaceFixture::connect(root.path()).await;
    let pool = &fixture.pool;
    let mut handle = (*pool.client("workspace").unwrap()).clone();
    handle.name = "board".into();
    handle.source = Some(ConfigSource::BoardStdio);
    handle.tools = BOARD_MODEL_TOOLS
        .iter()
        .chain(HOST_TOOLS)
        .map(|&name| Tool::new(name, "tool", serde_json::Map::new()))
        .collect();
    let handle = Arc::new(handle);
    let tasks = handle.tools.iter().find(|t| t.name == "tasks").unwrap();
    let bridge = crate::mcp::McpToolBridge::new("board", tasks, handle.clone())
        .with_output_store(pool, None);
    let manager: Arc<dyn peri_acp_types::tasks::TaskManager> =
        Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
    pool.bind_session_task_manager("coordinator", &manager);
    let context = || ToolContext::new(&[], ".").with_session_identity("coordinator", "turn");
    let stale = bridge.invoke(json!({}), context()).await.unwrap_err();
    assert!(stale.to_string().contains("Board connection changed"));
    assert!(manager.is_execution_idle());

    pool.clients.write().insert("board".into(), handle);
    let invalid = bridge
        .invoke(json!({"compact":"yes"}), context())
        .await
        .unwrap_err();
    assert!(invalid.to_string().contains("compact must be boolean"));
    assert!(manager.is_execution_idle());
}

#[tokio::test]
#[ignore = "requires the rs-board binary pointed to by PERI_BOARD_BIN"]
async fn live_board_stdio_recovers_a_lease_after_reconnect() {
    let root = tempfile::tempdir().unwrap();
    let (mut owner, spawner) = McpTaskOwner::new();
    let pool = Arc::new(McpClientPool::new_pending_with_spawner(spawner));
    pool.bind_workspace_scope(peri_acp_types::workspace::WorkspaceId::new())
        .unwrap();
    pool.set_builtin_available(false).unwrap();
    let binding = BoardStdio {
        binary: std::env::var_os("PERI_BOARD_BIN").unwrap().into(),
        dir: root.path().join("board data"),
        profile: "peri".into(),
    };
    let context = BuiltinInstanceContext::new(root.path().to_string_lossy()).with_board(binding);
    pool.set_builtin_instance_context(Arc::new(context))
        .unwrap();
    let (tx, _rx) = tokio::sync::watch::channel(McpInitStatus::Pending);
    McpClientPool::run_initialize(pool.clone(), root.path(), root.path(), tx, None).await;
    assert!(pool.has_instance("board"), "{}", pool.snapshot());
    let manager: Arc<dyn peri_acp_types::tasks::TaskManager> =
        Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
    pool.bind_session_task_manager("coordinator", &manager);
    let bridges = crate::mcp::tool_bridge::build_typed_tool_bridges(&pool);
    let board: Vec<_> = bridges
        .iter()
        .filter(|bridge| bridge.is_managed_board())
        .collect();
    assert_eq!(board.len(), BOARD_MODEL_TOOLS.len());
    for tool in board {
        assert!(crate::coordinator::coordinator_tool_allowed(tool));
        assert!(BOARD_MODEL_TOOLS.contains(&tool.original_tool_name()));
        assert!(tool.visible_to_model());
        assert_eq!(
            tool.name(),
            format!("mcp__board__{}", tool.original_tool_name())
        );
        assert!(!tool.is_direct());
    }
    let context = || ToolContext::new(&[], ".").with_session_identity("coordinator", "turn");
    let handle = pool.client("board").unwrap();
    let host_only = handle
        .tools
        .iter()
        .find(|tool| tool.name == "task_claim_ready")
        .unwrap();
    // Even an untyped bridge built without the pool's allowlist cannot call a lease method.
    for name in ["board", "alias"] {
        let forged = crate::mcp::McpToolBridge::new(name, host_only, handle.clone());
        assert!(!forged.visible_to_model());
        let denied = forged
            .invoke(json!({"channel":"work"}), context())
            .await
            .unwrap_err();
        assert!(denied
            .downcast_ref::<crate::mcp::ToolCallError>()
            .is_some_and(|error| matches!(error, crate::mcp::ToolCallError::PolicyDenied { .. })));
    }
    let create = bridges
        .iter()
        .find(|bridge| bridge.name() == "mcp__board__task_create")
        .unwrap()
        .invoke(json!({"channel":"work","text":"test checkout".repeat(100),"key":"impl-1","resource":"checkout"}), context())
        .await
        .unwrap();
    let task: Value = serde_json::from_str(&create).unwrap();
    let claim = pool
        .call_board_tool(
            "task_claim_ready",
            json!({"channel":"work","leaseSeconds":120}),
        )
        .await
        .unwrap();
    let claim: Value = serde_json::from_str(&claim).unwrap();
    assert!(claim["proof"].is_string());
    assert!(claim["task"]["id"].is_string());
    assert_eq!(claim["task"]["id"], task["task"]["id"]);
    pool.clone().reconnect_board().await.unwrap();
    let renewed = pool
        .call_board_tool(
            "task_renew",
            json!({"proof":claim["proof"],"leaseSeconds":120}),
        )
        .await
        .unwrap();
    let renewed: Value = serde_json::from_str(&renewed).unwrap();
    pool.call_board_tool(
        "task_complete",
        json!({"proof":renewed["proof"], "result":"done"}),
    )
    .await
    .unwrap();
    // Resolve aliases from the actual native task list after reconnect,
    // not from a process-local cache or a coordinator's transcript.
    let bridges = crate::mcp::tool_bridge::build_typed_tool_bridges(&pool);
    let tool = |name: &str| {
        bridges
            .iter()
            .find(|b| b.original_tool_name() == name && b.is_managed_board())
            .unwrap()
    };
    assert!(tool("tasks").parameters()["properties"]["compact"].is_object());
    let call = |name: &str, input: Value| {
        let bridge = tool(name);
        async move {
            let raw = bridge
                .invoke(
                    input,
                    ToolContext::new(&[], ".").with_session_identity("coordinator", "turn"),
                )
                .await
                .unwrap();
            serde_json::from_str::<Value>(&raw).unwrap()
        }
    };
    let created = call(
        "task_create",
        json!({
            "channel":"work","key":"review-1","text":"review","needs":["impl-1"],
            "labels":{"kind":"review"}
        }),
    )
    .await;
    assert_eq!(created["task"]["task"]["needs"][0], task["task"]["id"]);
    let update = call(
        "task_update",
        json!({
            "action":"needs","id":"review-1","needs":["impl-1"]
        }),
    )
    .await;
    assert_eq!(update["task"]["task"]["needs"][0], task["task"]["id"]);
    let thread = call("read", json!({"id":"impl-1","after":"0"})).await;
    assert_eq!(thread["message"]["labels"]["resource"], "checkout");
    let by_thread = call("read", json!({"id":thread["message"]["thread"]})).await;
    assert_eq!(by_thread["message"]["id"], task["task"]["id"]);
    let compact = call("tasks", json!({"channel":"work","state":"all"})).await;
    let full = call(
        "tasks",
        json!({"channel":"work","state":"all","compact":false}),
    )
    .await;
    assert!(compact["tasks"][0]["message"]["text"]
        .as_str()
        .unwrap()
        .ends_with('…'));
    assert_eq!(
        full["tasks"][0]["message"]["text"],
        "test checkout".repeat(100)
    );
    let held = pool
        .call_board_tool(
            "task_claim_ready",
            json!({"channel":"work","leaseSeconds":120}),
        )
        .await
        .unwrap();
    let held: Value = serde_json::from_str(&held).unwrap();
    let completed = "PASS verified ".repeat(110);
    let reply = format!("Attempt 1 · part 1\n{completed}");
    pool.call_board_tool("reply", json!({"re":held["task"]["id"],"text":reply}))
        .await
        .unwrap();
    let summary = peri_acp_types::board::evidence::summary(&completed, 1, 1, false, None);
    pool.call_board_tool(
        "task_complete",
        json!({"proof":held["proof"],"result":summary}),
    )
    .await
    .unwrap();
    let read = call("read", json!({"id":"review-1"})).await;
    assert_eq!(read["message"]["task"]["verdict"], "pass");
    assert_eq!(read["message"]["task"]["fullEvidence"], completed);
    assert!(pool.shutdown().await.is_complete());
    let _ = owner.shutdown().await;
}

#[test]
fn activity_and_global_counts_are_negotiated_without_weakening_host_access() {
    let mut tools: Vec<_> = BOARD_MODEL_TOOLS
        .iter()
        .chain(HOST_TOOLS)
        .map(|&name| Tool::new(name, "tool", serde_json::Map::new()))
        .collect();
    let request = json!({"channel":"work","overview":true,"limit":1});
    let mut legacy = request.clone();
    prepare_read(&tools, "tasks", &mut legacy).unwrap();
    assert_eq!(legacy, json!({"channel":"work","limit":1}));
    assert_eq!(
        prepare_read(&tools, "activity", &mut json!({})).unwrap_err(),
        "board_upgrade_required"
    );
    let task_tool = tools.iter_mut().find(|tool| tool.name == "tasks").unwrap();
    *task_tool = Tool::new(
        "tasks",
        "tasks",
        json!({"properties":{"overview":{"type":"boolean"}}})
            .as_object()
            .unwrap()
            .clone(),
    );
    tools.push(Tool::new("activity", "activity", serde_json::Map::new()));
    assert!(compatible(&tools));
    assert!(!BOARD_MODEL_TOOLS.contains(&"activity"));
    let mut modern = request.clone();
    prepare_read(&tools, "tasks", &mut modern).unwrap();
    assert_eq!(modern, request);
    assert!(prepare_read(&tools, "activity", &mut json!({})).is_ok());
    tools.push(tools.last().unwrap().clone());
    assert!(!compatible(&tools));
}
