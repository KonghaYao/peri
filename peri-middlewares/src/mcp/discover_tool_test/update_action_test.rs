// ─── update 动作：真实刷新、主执行身份与错误脱敏 ──────────────────────────────

const UPDATE_FIXTURE_SCRIPT: &str = r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req: continue
    method = req.get("method")
    if method == "initialize":
        r = {"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{}},"serverInfo":{"name":"update-fixture","version":"1"}}
    elif method == "tools/list":
        r = {"tools":[{"name":"echo","description":"fixture","inputSchema":{"type":"object","properties":{}}}]}
    elif method == "resources/list": r = {"resources":[]}
    elif method == "resources/templates/list": r = {"resourceTemplates":[]}
    elif method == "ping": r = {}
    else:
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32601,"message":"Method not found"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":r}), flush=True)
"#;

fn update_python_command() -> &'static str {
    if cfg!(windows) { "python" } else { "python3" }
}

fn update_server_entry() -> Value {
    json!({
        "command": update_python_command(),
        "args": ["-u", "-c", UPDATE_FIXTURE_SCRIPT]
    })
}

struct UpdateFixture {
    _dir: tempfile::TempDir,
    cwd: PathBuf,
    global_mcp_path: PathBuf,
    owner: crate::mcp::task_scope::McpTaskOwner,
    pool: Arc<McpClientPool>,
}

impl UpdateFixture {
    fn new(global_settings: Option<PathBuf>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let global_settings =
            global_settings.unwrap_or_else(|| dir.path().join("global").join("settings.json"));
        let global_mcp_path = peri_config::mcp::global_mcp_path(&global_settings);
        let (owner, spawner) = crate::mcp::task_scope::McpTaskOwner::new();
        let mut pool = McpClientPool::new_empty_with_cache_policy(
            crate::mcp::config::McpCachePolicy::Disabled,
        );
        pool.task_spawner = spawner;
        pool.bind_execution_cwd(&cwd).unwrap();
        let scope =
            peri_config::ConfigurationScope::try_new(cwd.clone(), global_settings).unwrap();
        let snapshot = Arc::new(
            peri_config::ConfigurationSnapshot::resolve(
                scope,
                peri_config::ConfigurationInputs::default(),
            )
            .unwrap(),
        );
        pool.set_configuration_snapshot(snapshot).unwrap();
        *pool.init_status.write() = crate::mcp::McpInitStatus::Ready { total: 0 };
        Self {
            _dir: dir,
            cwd,
            global_mcp_path,
            owner,
            pool: Arc::new(pool),
        }
    }

    fn write_project(&self, servers: Value) {
        let path = self.cwd.join(".mcp.json");
        std::fs::write(path, serde_json::to_string_pretty(&json!({ "mcpServers": servers })).unwrap())
            .unwrap();
    }

    fn main_tool(&self) -> DiscoverMCPTool {
        DiscoverMCPTool::new(Arc::clone(&self.pool), None).with_session_id("s1")
    }

    async fn cleanup(mut self) {
        self.pool.begin_shutdown();
        self.owner.shutdown().await;
        self.pool.shutdown().await;
    }
}

async fn invoke_update(tool: &DiscoverMCPTool, cwd: &str, params: Value) -> Value {
    let out = tool
        .invoke(
            json!({ "method": "update", "params": params }),
            ToolContext::new(&[], cwd).with_session_identity("s1", "turn-1"),
        )
        .await
        .expect("invoke 恒 Ok");
    serde_json::from_str(&out).expect("invoke 输出应为合法 JSON")
}

#[tokio::test]
async fn update_action_refreshes_named_server() {
    use std::sync::atomic::Ordering;

    let fixture = UpdateFixture::new(None);
    fixture.write_project(json!({ "docs": update_server_entry() }));
    let before = fixture.pool.catalog_generation.load(Ordering::Acquire);
    let tool = fixture.main_tool();
    let result = invoke_update(&tool, fixture.cwd.to_str().unwrap(), json!({ "server": "docs" })).await;

    assert_eq!(result["server"], "docs");
    assert_eq!(result["status"], "connected");
    assert_eq!(result["source"], "project");
    let generation = result["generation"].as_u64().expect("generation 应为 u64");
    assert!(generation > before, "刷新必须推进 catalog generation");
    let handle = fixture.pool.client("docs").expect("刷新后应存在句柄");
    assert!(matches!(handle.status, ClientStatus::Connected), "{:?}", handle.status);
    assert!(handle.tools.iter().any(|tool| tool.name.as_ref() == "echo"));
    fixture.cleanup().await;
}

#[tokio::test]
async fn update_action_rejects_child_profile() {
    let tool = make_tool_box(None).with_session_id("main");
    let out = tool
        .invoke(
            json!({ "method": "update", "params": { "server": "docs" } }),
            ToolContext::new(&[], "/tmp").with_session_identity("child", "turn"),
        )
        .await
        .expect("invoke 恒 Ok");
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["error"]["code"], -32000);
    assert_eq!(result["error"]["data"]["kind"], "update_unavailable");
    assert_eq!(result["error"]["data"]["retryable"], false);
    assert!(result["error"]["message"].as_str().unwrap().contains("主"));
}

#[tokio::test]
async fn update_action_errors_are_redacted() {
    let tool = make_tool_box(None);
    let missing = invoke(&tool, "update", json!({})).await;
    assert_eq!(missing["error"]["code"], -32602);
    assert_eq!(missing["error"]["data"]["kind"], "invalid_request");
    assert_eq!(missing["error"]["data"]["retryable"], false);
    let wrong_type = invoke(&tool, "update", json!({ "server": 42 })).await;
    assert_eq!(wrong_type["error"]["code"], -32602);
    assert_eq!(wrong_type["error"]["data"]["kind"], "invalid_request");
    let non_object = tool
        .invoke(
            json!({ "method": "update", "params": "not-an-object" }),
            ToolContext::new(&[], "/tmp"),
        )
        .await
        .expect("invoke 恒 Ok");
    let non_object: Value = serde_json::from_str(&non_object).unwrap();
    assert_eq!(non_object["error"]["code"], -32602);
    assert_eq!(non_object["error"]["data"]["kind"], "invalid_request");

    let secret = "sk-update-secret-value";
    let dir = tempfile::tempdir().unwrap();
    let secret_dir = dir.path().join(format!("token={secret}"));
    std::fs::create_dir_all(&secret_dir).unwrap();
    let fixture = UpdateFixture::new(Some(secret_dir.join("settings.json")));
    std::fs::write(&fixture.global_mcp_path, "{broken").unwrap();
    fixture.write_project(json!({}));
    let tool = fixture.main_tool();
    let cwd = fixture.cwd.to_str().unwrap();
    let invalid = invoke_update(&tool, cwd, json!({ "server": "docs" })).await;
    assert_eq!(invalid["error"]["code"], -32000);
    assert_eq!(invalid["error"]["data"]["kind"], "invalid_config");
    assert_eq!(invalid["error"]["data"]["retryable"], true);
    let message = invalid["error"]["message"].as_str().unwrap();
    assert!(!message.contains(secret), "错误消息不得泄漏秘密: {message}");
    assert!(message.contains("<redacted>"), "动态路径必须脱敏: {message}");

    std::fs::write(&fixture.global_mcp_path, r#"{"mcpServers":{}}"#).unwrap();
    let not_found = invoke_update(&tool, cwd, json!({ "server": "docs" })).await;
    assert_eq!(not_found["error"]["code"], -32001);
    assert_eq!(not_found["error"]["data"]["kind"], "not_found");
    assert_eq!(not_found["error"]["data"]["retryable"], false);
    assert!(not_found["error"]["message"].as_str().unwrap().contains("docs"));

    fixture.write_project(json!({
        "docs": {
            "command": update_python_command(),
            "args": ["-u", "-c", UPDATE_FIXTURE_SCRIPT],
            "system_mcp": true
        }
    }));
    let system = invoke_update(&tool, cwd, json!({ "server": "docs" })).await;
    assert_eq!(system["error"]["code"], -32000);
    assert_eq!(system["error"]["data"]["kind"], "system_mcp");
    assert_eq!(system["error"]["data"]["retryable"], false);

    fixture.write_project(json!({
        "docs": {
            "command": update_python_command(),
            "args": ["-c", "import sys; sys.exit(1)"]
        }
    }));
    let startup = invoke_update(&tool, cwd, json!({ "server": "docs" })).await;
    assert_eq!(startup["error"]["code"], -32603);
    assert_eq!(startup["error"]["data"]["kind"], "startup_failed");
    assert_eq!(startup["error"]["data"]["retryable"], true);
    fixture.cleanup().await;
}
