//! 单实例 MCP 刷新池服务：磁盘解析、生命周期与并发/取消回归。
// 进程存活断言依赖 Unix `kill -0`，Windows 无等价只读检查；整模块仅在 Unix 运行。
#![cfg(unix)]

use super::*;
use crate::mcp::client::ClientStatus;
use crate::mcp::config::disk::{resolve_server_from_disk, DiskConfigError};
use crate::mcp::config::{ConfigSource, McpCachePolicy};
use crate::mcp::task_scope::McpTaskOwner;
use crate::mcp::{McpInitStatus, McpTaskShutdownReport};
use peri_acp_types::mcp_control::SessionMcpCatalogSnapshot;
use peri_acp_types::plugin::McpServerConfig;
use peri_config::{ConfigurationInputs, ConfigurationScope, ConfigurationSnapshot};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const FIXTURE_SCRIPT: &str = r#"
import json, os, sys, time
marker = os.environ.get("FIXTURE_MARKER")
if marker:
    open(marker, "w", encoding="utf-8").write(f"{os.getpid()}:{os.environ.get('FIXTURE_VERSION', '')}")
tool = os.environ.get("FIXTURE_TOOL", "echo")
delay = float(os.environ.get("FIXTURE_DELAY", "0"))
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req: continue
    method = req.get("method")
    if method == "initialize":
        if delay > 0: time.sleep(delay)
        result = {"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{}},"serverInfo":{"name":"refresh-fixture","version":"1"}}
    elif method == "tools/list":
        result = {"tools":[{"name":tool,"description":"fixture","inputSchema":{"type":"object","properties":{}}}]}
    elif method == "tools/call": result = {"content":[{"type":"text","text":str(os.getpid())}],"isError":False}
    elif method == "resources/list": result = {"resources":[]}
    elif method == "resources/templates/list": result = {"resourceTemplates":[]}
    elif method == "ping": result = {}
    else:
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32601,"message":"Method not found"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":result}), flush=True)
"#;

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

fn server_entry_with_env(tool: &str, env: &[(&str, &str)]) -> Value {
    let mut entry = server_entry(tool);
    let map = entry["env"].as_object_mut().unwrap();
    for (key, value) in env {
        map.insert((*key).to_string(), json!(value));
    }
    entry
}

fn server_entry_config(tool: &str) -> McpServerConfig {
    serde_json::from_value(server_entry(tool)).unwrap()
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

fn read_marker(path: &Path) -> Option<(u32, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let (pid, version) = text.split_once(':')?;
    Some((pid.parse().ok()?, version.to_string()))
}

async fn wait_marker(path: &Path) -> (u32, String) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(parsed) = read_marker(path) {
            return parsed;
        }
        assert!(Instant::now() < deadline, "fixture marker was not written");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn assert_process_gone(pid: u32) {
    assert!(!process_alive(pid), "process {pid} must have exited");
}

struct PoolFixture {
    dir: tempfile::TempDir,
    cwd: PathBuf,
    global_mcp_path: PathBuf,
    owner: McpTaskOwner,
    pool: Arc<McpClientPool>,
}

impl PoolFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let global_settings = dir.path().join("global").join("settings.json");
        let global_mcp_path = peri_config::mcp::global_mcp_path(&global_settings);
        let (owner, spawner) = McpTaskOwner::new();
        let mut pool = McpClientPool::new_empty_with_cache_policy(McpCachePolicy::Disabled);
        pool.task_spawner = spawner;
        pool.bind_execution_cwd(&cwd).unwrap();
        let scope = ConfigurationScope::try_new(cwd.clone(), global_settings).unwrap();
        let snapshot = Arc::new(
            ConfigurationSnapshot::resolve(scope, ConfigurationInputs::default()).unwrap(),
        );
        pool.set_configuration_snapshot(snapshot).unwrap();
        *pool.init_status.write() = McpInitStatus::Ready { total: 0 };
        Self {
            dir,
            cwd,
            global_mcp_path,
            owner,
            pool: Arc::new(pool),
        }
    }

    fn project_mcp_path(&self) -> PathBuf {
        self.cwd.join(".mcp.json")
    }

    fn write_project(&self, servers: Value) {
        write_json(&self.project_mcp_path(), &json!({"mcpServers": servers}));
    }

    fn write_global(&self, servers: Value) {
        write_json(&self.global_mcp_path, &json!({"mcpServers": servers}));
    }

    fn snapshot(&self) -> Arc<SessionMcpCatalogSnapshot> {
        crate::mcp::control::catalog_source(self.pool.clone(), "s1", None).snapshot()
    }

    fn has_tool(&self, tool: &str) -> bool {
        self.snapshot()
            .tools
            .iter()
            .any(|item| item.mcp_tool_name() == Some(tool))
    }

    fn has_server_tool(&self, server: &str, tool: &str) -> bool {
        self.snapshot().tools.iter().any(|item| {
            item.mcp_server_name() == Some(server) && item.mcp_tool_name() == Some(tool)
        })
    }

    fn has_tool_for(&self, server: &str) -> bool {
        self.snapshot()
            .tools
            .iter()
            .any(|item| item.mcp_server_name() == Some(server))
    }

    fn live_process_count(&self, server: &str) -> usize {
        self.pool
            .server_slot(server)
            .processes
            .lock()
            .iter()
            .filter(|process| !process.is_stopped())
            .count()
    }

    async fn refresh(&self, server: &str) -> Result<McpRefreshOutcome, McpRefreshError> {
        self.pool
            .refresh_server_from_disk("s1", server, &CancellationToken::new())
            .await
    }

    async fn pid_of(&self, server: &str, tool: &str) -> u32 {
        self.pool
            .call_instance_tool(server, tool, json!({}), None)
            .await
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    async fn cleanup(mut self) {
        self.pool.begin_shutdown();
        assert_eq!(self.owner.shutdown().await, McpTaskShutdownReport::Complete);
        assert!(self.pool.shutdown().await.is_complete());
    }
}

#[tokio::test]
async fn refresh_starts_unconfigured_server_from_project_mcp() {
    let f = PoolFixture::new();
    f.write_project(json!({"docs": server_entry("echo")}));
    let before = f.snapshot();
    let outcome = f.refresh("docs").await.unwrap();
    assert_eq!(outcome.server, "docs");
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    assert_eq!(outcome.source, "project");
    assert!(outcome.generation > before.generation);
    assert!(f.has_tool("echo"));
    assert_eq!(
        f.pool.configs.read().get("docs").unwrap().source,
        Some(ConfigSource::Project(f.project_mcp_path()))
    );
    let pid = f.pid_of("docs", "echo").await;
    assert!(process_alive(pid));
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_replaces_running_server_without_touching_other_servers() {
    let f = PoolFixture::new();
    f.write_project(json!({
        "docs": server_entry("echo"),
        "other": server_entry("echo"),
    }));
    f.refresh("docs").await.unwrap();
    f.refresh("other").await.unwrap();
    let docs_pid = f.pid_of("docs", "echo").await;
    let other_pid = f.pid_of("other", "echo").await;
    let old_docs_handle = f.pool.client("docs").unwrap();
    let other_handle = f.pool.client("other").unwrap();

    f.write_project(json!({
        "docs": server_entry("echo_v2"),
        "other": server_entry("echo"),
    }));
    let outcome = f.refresh("docs").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    assert_process_gone(docs_pid);
    assert!(!old_docs_handle.call_gate.is_open());
    assert!(Arc::ptr_eq(&other_handle, &f.pool.client("other").unwrap()));
    assert!(other_handle.call_gate.is_open());
    assert_eq!(f.pid_of("other", "echo").await, other_pid);
    assert!(f.has_server_tool("docs", "echo_v2"));
    assert!(f.has_server_tool("other", "echo"));
    let new_docs_pid = f.pid_of("docs", "echo_v2").await;
    assert_ne!(new_docs_pid, docs_pid);
    assert!(process_alive(new_docs_pid));
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_prefers_project_then_global_and_reports_source() {
    let f = PoolFixture::new();
    f.write_global(json!({
        "shared": server_entry("global_echo"),
        "globalonly": server_entry("global_only_echo"),
    }));
    f.write_project(json!({
        "shared": server_entry("project_echo"),
        "projectonly": server_entry("project_only_echo"),
    }));
    let shared = f.refresh("shared").await.unwrap();
    assert_eq!(shared.source, "project");
    assert_eq!(shared.status, McpRefreshStatus::Connected);
    assert_eq!(
        f.pool.configs.read().get("shared").unwrap().source,
        Some(ConfigSource::Project(f.project_mcp_path()))
    );
    let global_only = f.refresh("globalonly").await.unwrap();
    assert_eq!(global_only.source, "global");
    assert_eq!(
        f.pool.configs.read().get("globalonly").unwrap().source,
        Some(ConfigSource::Global(f.global_mcp_path.clone()))
    );
    let project_only = f.refresh("projectonly").await.unwrap();
    assert_eq!(project_only.source, "project");
    assert!(f.has_tool("project_echo"));
    assert!(!f.has_tool("global_echo"));
    assert!(f.has_tool("global_only_echo"));
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_rejects_protected_sources_and_system_mcp() {
    let f = PoolFixture::new();
    let cases = [
        ("plugin_srv", ConfigSource::Plugin),
        (
            "builtin_srv",
            ConfigSource::Builtin {
                instance: "cron".into(),
            },
        ),
        ("workspace_srv", ConfigSource::WorkspaceRemote),
        ("acp_srv", ConfigSource::Acp),
    ];
    for (name, source) in cases {
        let mut config = server_entry_config("echo");
        config.source = Some(source.clone());
        f.pool.configs.write().insert(name.into(), config);
        let error = f.refresh(name).await.unwrap_err();
        match error {
            McpRefreshError::ProtectedSource { server, .. } => assert_eq!(server, name),
            other => panic!("expected protected source for {name}, got {other:?}"),
        }
        assert_eq!(
            f.pool.configs.read().get(name).unwrap().source,
            Some(source)
        );
    }

    let none_config = server_entry_config("echo");
    f.pool
        .configs
        .write()
        .insert("unknown_srv".into(), none_config);
    let error = f.refresh("unknown_srv").await.unwrap_err();
    assert!(matches!(
        error,
        McpRefreshError::ProtectedSource { ref source, .. } if source == "none"
    ));

    let acp_handle = f
        .pool
        .install_acp_connection_for_test("s1", "acp-decl", "acp_live");
    let error = f.refresh("acp_live").await.unwrap_err();
    assert!(matches!(
        error,
        McpRefreshError::ProtectedSource { ref source, .. } if source == "acp"
    ));
    assert!(Arc::ptr_eq(
        &acp_handle,
        &f.pool.client("acp_live").unwrap()
    ));
    assert!(acp_handle.call_gate.is_open());

    let mut current_system = server_entry_config("echo");
    current_system.source = Some(ConfigSource::Project(f.project_mcp_path()));
    current_system.system_mcp = Some(true);
    f.pool
        .configs
        .write()
        .insert("sys_current".into(), current_system);
    assert!(matches!(
        f.refresh("sys_current").await,
        Err(McpRefreshError::SystemMcp { .. })
    ));

    // 运行中的项目实例：候选配置带 system_mcp 时旧实例与工具原样保留
    f.write_project(json!({"docs": server_entry("echo")}));
    f.refresh("docs").await.unwrap();
    let old_pid = f.pid_of("docs", "echo").await;
    let old_handle = f.pool.client("docs").unwrap();
    f.write_project(json!({"docs": {
        "command": python_command(),
        "args": ["-u", "-c", FIXTURE_SCRIPT],
        "system_mcp": true
    }}));
    assert!(matches!(
        f.refresh("docs").await,
        Err(McpRefreshError::SystemMcp { .. })
    ));
    assert_eq!(f.pid_of("docs", "echo").await, old_pid);
    assert!(old_handle.call_gate.is_open());
    assert!(Arc::ptr_eq(&old_handle, &f.pool.client("docs").unwrap()));

    // reserved builtin 名与候选 system_mcp 不安装新实例
    assert!(matches!(
        f.refresh("workspace").await,
        Err(McpRefreshError::InvalidName(_))
    ));
    f.write_project(json!({"sys_candidate": {
        "command": python_command(),
        "args": ["-u", "-c", FIXTURE_SCRIPT],
        "system_mcp": true
    }}));
    assert!(matches!(
        f.refresh("sys_candidate").await,
        Err(McpRefreshError::SystemMcp { .. })
    ));
    assert!(!f.pool.configs.read().contains_key("sys_candidate"));
    assert!(f.pool.client("sys_candidate").is_none());
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_disabled_closes_and_marks_disabled() {
    let f = PoolFixture::new();
    f.write_project(json!({"docs": server_entry("echo")}));
    f.refresh("docs").await.unwrap();
    let pid = f.pid_of("docs", "echo").await;
    let old_handle = f.pool.client("docs").unwrap();
    let before_generation = f.pool.catalog_generation.load(Ordering::Acquire);

    f.write_project(json!({"docs": {
        "command": python_command(),
        "args": ["-u", "-c", FIXTURE_SCRIPT],
        "env": {"FIXTURE_TOOL": "echo"},
        "disabled": true
    }}));
    let outcome = f.refresh("docs").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Disabled);
    assert_eq!(outcome.source, "project");
    assert!(outcome.generation > before_generation);
    assert_process_gone(pid);
    assert!(!old_handle.call_gate.is_open());
    let handle = f.pool.client("docs").unwrap();
    assert_eq!(handle.status, ClientStatus::Disabled);
    {
        let configs = f.pool.configs.read();
        assert_eq!(configs.get("docs").unwrap().disabled, Some(true));
        assert_eq!(
            configs.get("docs").unwrap().source,
            Some(ConfigSource::Project(f.project_mcp_path()))
        );
    }
    assert!(!f.has_tool_for("docs"));
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_dynamic_registers_loader_without_connect() {
    let f = PoolFixture::new();
    f.write_project(json!({"lazy": {
        "command": "must-not-start",
        "args": [],
        "dynamic": true
    }}));
    let outcome = f.refresh("lazy").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Dynamic);
    assert_eq!(outcome.source, "project");
    assert!(f.pool.client("lazy").is_none());
    assert!(f.pool.configs.read().get("lazy").unwrap().dynamic);
    let snapshot = f.snapshot();
    assert!(snapshot.tools.iter().any(|tool| {
        tool.mcp_server_name() == Some("lazy") && tool.name().starts_with("LoadMCP__")
    }));

    f.write_project(json!({"lazy": server_entry("echo")}));
    let outcome = f.refresh("lazy").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    let snapshot = f.snapshot();
    assert!(snapshot
        .tools
        .iter()
        .all(|tool| !tool.name().starts_with("LoadMCP__")));
    f.pid_of("lazy", "echo").await;
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_invalid_or_missing_config_preserves_old_instance() {
    let f = PoolFixture::new();
    f.write_project(json!({"docs": server_entry("echo")}));
    f.refresh("docs").await.unwrap();
    let old_pid = f.pid_of("docs", "echo").await;
    let old_handle = f.pool.client("docs").unwrap();
    let old_config = f.pool.configs.read().get("docs").unwrap().clone();
    let old_generation = f.pool.catalog_generation.load(Ordering::Acquire);

    std::fs::write(f.project_mcp_path(), "{not json").unwrap();
    let error = f.refresh("docs").await.unwrap_err();
    match &error {
        McpRefreshError::InvalidConfig { path, reason } => {
            assert_eq!(path, &f.project_mcp_path().display().to_string());
            assert!(!reason.is_empty());
            assert!(!reason.contains("{not json"));
        }
        other => panic!("expected InvalidConfig, got {other:?}"),
    }

    std::fs::write(
        f.project_mcp_path(),
        r#"{"mcpServers":{"docs":{"command":123,"env":{"TOKEN":"super-secret-value"}}}}"#,
    )
    .unwrap();
    let error = f.refresh("docs").await.unwrap_err();
    let text = error.to_string();
    assert!(
        matches!(error, McpRefreshError::InvalidConfig { .. }),
        "{text}"
    );
    assert!(!text.contains("super-secret-value"), "{text}");

    f.write_project(json!({"docs": {
        "command": python_command(),
        "args": ["-u", "-c", FIXTURE_SCRIPT],
        "disabled": true,
        "system_mcp": true
    }}));
    let error = f.refresh("docs").await.unwrap_err();
    match &error {
        McpRefreshError::InvalidConfig { reason, .. } => {
            assert!(reason.contains("docs"), "{reason}");
        }
        other => panic!("expected InvalidConfig, got {other:?}"),
    }

    f.write_project(json!({"other": server_entry("echo")}));
    let error = f.refresh("docs").await.unwrap_err();
    assert!(matches!(
        error,
        McpRefreshError::NotFound { ref server } if server == "docs"
    ));

    f.write_project(json!({"docs": server_entry("echo")}));
    std::fs::create_dir_all(f.global_mcp_path.parent().unwrap()).unwrap();
    std::fs::write(&f.global_mcp_path, "{broken").unwrap();
    let error = f.refresh("docs").await.unwrap_err();
    match &error {
        McpRefreshError::InvalidConfig { path, .. } => {
            assert_eq!(path, &f.global_mcp_path.display().to_string());
        }
        other => panic!("expected InvalidConfig, got {other:?}"),
    }

    assert_eq!(f.pid_of("docs", "echo").await, old_pid);
    assert!(old_handle.call_gate.is_open());
    assert!(Arc::ptr_eq(&old_handle, &f.pool.client("docs").unwrap()));
    assert_eq!(
        f.pool.configs.read().get("docs").unwrap().command,
        old_config.command
    );
    assert_eq!(
        f.pool.catalog_generation.load(Ordering::Acquire),
        old_generation
    );
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_startup_failure_is_retryable_without_duplicate_process() {
    let f = PoolFixture::new();
    f.write_project(json!({"docs": server_entry("echo")}));
    f.refresh("docs").await.unwrap();
    let first_pid = f.pid_of("docs", "echo").await;
    let first_handle = f.pool.client("docs").unwrap();

    f.write_project(json!({"docs": {
        "command": python_command(),
        "args": ["-c", "import sys; sys.exit(1)"]
    }}));
    let error = f.refresh("docs").await.unwrap_err();
    assert!(
        matches!(error, McpRefreshError::StartupFailed { ref server, ref reason }
            if server == "docs" && !reason.is_empty()),
        "{error:?}"
    );
    assert_process_gone(first_pid);
    assert!(!first_handle.call_gate.is_open());
    assert!(f
        .pool
        .configs
        .read()
        .get("docs")
        .unwrap()
        .args
        .as_ref()
        .is_some_and(|args| args.iter().any(|arg| arg.contains("sys.exit(1)"))));
    let failed = f.pool.client("docs").unwrap();
    assert!(
        matches!(failed.status, ClientStatus::Failed(_)),
        "{:?}",
        failed.status
    );

    f.write_project(json!({"docs": server_entry("echo")}));
    let outcome = f.refresh("docs").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    let second_pid = f.pid_of("docs", "echo").await;
    assert_ne!(second_pid, first_pid);
    assert!(process_alive(second_pid));
    assert_eq!(f.live_process_count("docs"), 1);

    let outcome = f.refresh("docs").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    let third_pid = f.pid_of("docs", "echo").await;
    assert_ne!(third_pid, second_pid);
    assert_process_gone(second_pid);
    assert_eq!(f.live_process_count("docs"), 1);
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_missing_dependencies_keeps_skipped_config_and_is_retryable() {
    let f = PoolFixture::new();
    let var = "PERI_REFRESH_MISSING_DEP_XYZ";
    std::env::remove_var(var);
    f.write_project(json!({"search": {
        "command": "must-not-start",
        "args": [],
        "env": {"SEARCH_TOKEN": format!("${{{var}}}")},
        "x-registry": {
            "registry": "https://registry.example.org",
            "name": "org.example/search",
            "version": "1.0.0",
            "install": {"type": "npm", "registryBaseUrl": "https://npm.example.org/", "identifier": "@example/search-mcp", "version": "1.0.0"},
            "inputs": [{"env": "SEARCH_TOKEN", "target": "/env/SEARCH_TOKEN", "required": true, "secret": true}]
        }
    }}));
    let error = f.refresh("search").await.unwrap_err();
    match error {
        McpRefreshError::MissingDependencies { server, reason } => {
            assert_eq!(server, "search");
            assert!(reason.contains("SEARCH_TOKEN"), "{reason}");
        }
        other => panic!("expected MissingDependencies, got {other:?}"),
    }
    {
        let configs = f.pool.configs.read();
        let stored = configs.get("search").expect("skipped config is preserved");
        assert!(stored.x_registry.is_some());
    }
    assert!(f.pool.server_slot("search").stopped.load(Ordering::Acquire));
    let handle = f.pool.client("search").unwrap();
    assert!(
        matches!(&handle.status, ClientStatus::Skipped(reason) if reason.contains("SEARCH_TOKEN")),
        "{:?}",
        handle.status
    );
    assert!(!f.has_tool_for("search"));

    f.write_project(json!({"search": server_entry("echo")}));
    let outcome = f.refresh("search").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_preserves_session_policy_and_rejects_direct_widening() {
    let f = PoolFixture::new();
    f.write_project(json!({"docs": server_entry("echo")}));
    f.refresh("docs").await.unwrap();
    let allowlist = Arc::new(
        peri_acp_types::mcp_tool_policy::ToolAllowlist::parse(&json!(["echo"]))
            .unwrap()
            .unwrap(),
    );
    {
        let mut configs = f.pool.configs.write();
        let live = configs.get_mut("docs").unwrap();
        live.allowed_tools = Some(allowlist.clone());
        live.workspace_path = Some("/sandbox/workspace".into());
        live.defer_loading = None;
    }
    let outcome = f.refresh("docs").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    {
        let configs = f.pool.configs.read();
        let installed = configs.get("docs").unwrap();
        assert_eq!(installed.allowed_tools.as_ref(), Some(&allowlist));
        assert_eq!(
            installed.workspace_path.as_deref(),
            Some("/sandbox/workspace")
        );
        assert_eq!(installed.defer_loading, None);
    }

    let old_handle = f.pool.client("docs").unwrap();
    let old_pid = f.pid_of("docs", "echo").await;
    f.write_project(json!({"docs": {
        "command": python_command(),
        "args": ["-u", "-c", FIXTURE_SCRIPT],
        "env": {"FIXTURE_TOOL": "echo"},
        "defer_loading": false
    }}));
    let error = f.refresh("docs").await.unwrap_err();
    assert!(matches!(
        error,
        McpRefreshError::PolicyRelaxation { ref server, .. } if server == "docs"
    ));
    assert_eq!(f.pid_of("docs", "echo").await, old_pid);
    assert!(old_handle.call_gate.is_open());
    assert!(Arc::ptr_eq(&old_handle, &f.pool.client("docs").unwrap()));
    assert_eq!(
        f.pool
            .configs
            .read()
            .get("docs")
            .unwrap()
            .allowed_tools
            .as_ref(),
        Some(&allowlist)
    );

    {
        let mut configs = f.pool.configs.write();
        configs.get_mut("docs").unwrap().defer_loading = Some(false);
    }
    f.write_project(json!({"docs": server_entry("echo")}));
    let outcome = f.refresh("docs").await.unwrap();
    assert_eq!(outcome.status, McpRefreshStatus::Connected);
    assert_eq!(
        f.pool.configs.read().get("docs").unwrap().defer_loading,
        None
    );

    let mut live = f.pool.configs.read().get("docs").unwrap().clone();
    live.allowed_tools = Some(allowlist);
    let mut candidate = server_entry_config("echo");
    candidate.allowed_tools = Some(Arc::new(
        peri_acp_types::mcp_tool_policy::ToolAllowlist::parse(&json!(["other"]))
            .unwrap()
            .unwrap(),
    ));
    let error = merge_refresh_policy("docs", Some(&live), candidate).unwrap_err();
    assert!(matches!(
        error,
        McpRefreshError::PolicyRelaxation { ref server, .. } if server == "docs"
    ));
    let merged = merge_refresh_policy("docs", Some(&live), server_entry_config("echo")).unwrap();
    assert_eq!(merged.allowed_tools, live.allowed_tools);
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_serializes_concurrent_updates_and_latest_file_wins() {
    let f = PoolFixture::new();
    let marker = f.dir.path().join("started.log");
    let marker_text = marker.to_string_lossy().to_string();
    f.write_project(json!({"docs": server_entry_with_env(
        "v1_echo",
        &[
            ("FIXTURE_MARKER", marker_text.as_str()),
            ("FIXTURE_VERSION", "v1"),
            ("FIXTURE_DELAY", "0.4"),
        ]
    )}));
    let first = {
        let pool = f.pool.clone();
        tokio::spawn(async move {
            pool.refresh_server_from_disk("s1", "docs", &CancellationToken::new())
                .await
        })
    };
    let (first_pid, started_version) = wait_marker(&marker).await;
    assert_eq!(started_version, "v1");
    assert!(process_alive(first_pid));

    f.write_project(json!({"docs": server_entry_with_env(
        "v2_echo",
        &[
            ("FIXTURE_MARKER", marker_text.as_str()),
            ("FIXTURE_VERSION", "v2"),
        ]
    )}));
    let second = {
        let pool = f.pool.clone();
        tokio::spawn(async move {
            pool.refresh_server_from_disk("s1", "docs", &CancellationToken::new())
                .await
        })
    };
    let first_outcome = first.await.unwrap().unwrap();
    let second_outcome = second.await.unwrap().unwrap();
    assert_eq!(first_outcome.status, McpRefreshStatus::Connected);
    assert_eq!(second_outcome.status, McpRefreshStatus::Connected);
    assert!(second_outcome.generation > first_outcome.generation);
    let (second_pid, final_version) = read_marker(&marker).unwrap();
    assert_eq!(final_version, "v2");
    assert_ne!(second_pid, first_pid);
    assert_process_gone(first_pid);
    assert!(process_alive(second_pid));
    assert!(f.has_tool("v2_echo"));
    assert!(!f.has_tool("v1_echo"));
    assert_eq!(f.pid_of("docs", "v2_echo").await, second_pid);
    assert_eq!(f.live_process_count("docs"), 1);
    let version = f
        .pool
        .configs
        .read()
        .get("docs")
        .unwrap()
        .env
        .as_ref()
        .unwrap()
        .get("FIXTURE_VERSION")
        .cloned();
    assert_eq!(version.as_deref(), Some("v2"));
    f.cleanup().await;
}

#[tokio::test]
async fn refresh_cancellation_and_shutdown_leave_no_orphan_processes() {
    let f = PoolFixture::new();
    let marker = f.dir.path().join("cancel.log");
    let marker_text = marker.to_string_lossy().to_string();
    f.write_project(json!({"docs": server_entry("echo")}));
    f.refresh("docs").await.unwrap();
    let old_pid = f.pid_of("docs", "echo").await;

    f.write_project(json!({"docs": server_entry_with_env(
        "echo",
        &[
            ("FIXTURE_MARKER", marker_text.as_str()),
            ("FIXTURE_VERSION", "slow"),
            ("FIXTURE_DELAY", "30"),
        ]
    )}));
    let cancel = CancellationToken::new();
    let cancel_handle = cancel.clone();
    let pool = f.pool.clone();
    let waiter = tokio::spawn(async move {
        pool.refresh_server_from_disk("s1", "docs", &cancel_handle)
            .await
    });
    let (slow_pid, version) = wait_marker(&marker).await;
    assert_eq!(version, "slow");
    assert_process_gone(old_pid);
    cancel.cancel();
    let error = waiter.await.unwrap().unwrap_err();
    assert!(matches!(
        error,
        McpRefreshError::Cancelled { ref server } if server == "docs"
    ));
    // 调用方取消只停止等待；pool-owned 任务继续，池关闭收尾全部进程
    assert!(process_alive(slow_pid));
    let pool = f.pool.clone();
    f.cleanup().await;
    assert_process_gone(slow_pid);
    assert!(pool
        .server_slot("docs")
        .processes
        .lock()
        .iter()
        .all(|process| process.is_stopped()));
}

#[tokio::test]
async fn refresh_timeout_or_session_close_cleans_processes() {
    let f = PoolFixture::new();
    let marker = f.dir.path().join("session-close.log");
    let marker_text = marker.to_string_lossy().to_string();
    f.write_project(json!({"docs": server_entry_with_env(
        "echo",
        &[
            ("FIXTURE_MARKER", marker_text.as_str()),
            ("FIXTURE_VERSION", "slow"),
            ("FIXTURE_DELAY", "30"),
        ]
    )}));
    let pool = f.pool.clone();
    let waiter = tokio::spawn(async move {
        pool.refresh_server_from_disk("s1", "docs", &CancellationToken::new())
            .await
    });
    let (slow_pid, _) = wait_marker(&marker).await;
    f.cleanup().await;
    let result = waiter.await.unwrap();
    assert!(
        matches!(result, Err(McpRefreshError::PoolClosed)),
        "{result:?}"
    );
    assert_process_gone(slow_pid);
}

#[test]
fn disk_resolve_expands_env_validates_and_preserves_registry() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let global = dir.path().join("global").join(".mcp.json");
    std::env::set_var("PERI_REFRESH_TEST_TOKEN", "expanded-secret");
    std::fs::write(
        cwd.join(".mcp.json"),
        r#"{
            "mcpServers": {
                "docs": {
                    "command": "python3",
                    "args": ["--token", "${PERI_REFRESH_TEST_TOKEN}"],
                    "env": {"TOKEN": "${PERI_REFRESH_TEST_TOKEN}"},
                    "unknownField": {"ignored": true},
                    "x-registry": {
                        "registry": "https://registry.example.org",
                        "name": "org.example/docs",
                        "version": "1.0.0",
                        "install": {"type": "streamable-http", "url": "https://mcp.example.org/docs"}
                    }
                }
            }
        }"#,
    )
    .unwrap();
    let resolved = resolve_server_from_disk(&cwd, &global, "docs").unwrap();
    assert_eq!(resolved.source_label, "project");
    assert_eq!(
        resolved.source,
        ConfigSource::Project(cwd.join(".mcp.json"))
    );
    assert_eq!(
        resolved.config.source,
        Some(ConfigSource::Project(cwd.join(".mcp.json")))
    );
    assert_eq!(
        resolved.config.args.as_deref(),
        Some(&["--token".to_string(), "expanded-secret".to_string()][..])
    );
    assert_eq!(
        resolved
            .config
            .env
            .as_ref()
            .unwrap()
            .get("TOKEN")
            .map(String::as_str),
        Some("expanded-secret")
    );
    assert!(resolved.config.x_registry.is_some());
    std::env::remove_var("PERI_REFRESH_TEST_TOKEN");
}

#[test]
fn disk_resolve_errors_are_distinct_and_do_not_echo_values() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let global = dir.path().join("global").join(".mcp.json");

    for name in ["", "workspace", "Peri", "bad\nname"] {
        let error = resolve_server_from_disk(&cwd, &global, name).unwrap_err();
        assert!(
            matches!(error, DiskConfigError::InvalidName(_)),
            "{name:?}: {error:?}"
        );
    }
    let error = resolve_server_from_disk(&cwd, &global, "docs").unwrap_err();
    assert!(matches!(
        error,
        DiskConfigError::NotFound { ref server } if server == "docs"
    ));

    std::fs::write(cwd.join(".mcp.json"), "{broken").unwrap();
    let error = resolve_server_from_disk(&cwd, &global, "docs").unwrap_err();
    match &error {
        DiskConfigError::InvalidFile { path, .. } => {
            assert_eq!(path, &cwd.join(".mcp.json").display().to_string());
        }
        other => panic!("expected InvalidFile, got {other:?}"),
    }

    std::fs::write(
        cwd.join(".mcp.json"),
        r#"{"mcpServers":{"docs":{"command":"python3","disabled":true,"system_mcp":true}}}"#,
    )
    .unwrap();
    let error = resolve_server_from_disk(&cwd, &global, "docs").unwrap_err();
    match &error {
        DiskConfigError::InvalidServer {
            server,
            path,
            reason,
            ..
        } => {
            assert_eq!(server, "docs");
            assert_eq!(path, &cwd.join(".mcp.json").display().to_string());
            assert!(reason.contains("disabled = true"), "{reason}");
        }
        other => panic!("expected InvalidServer, got {other:?}"),
    }

    std::fs::write(
        cwd.join(".mcp.json"),
        r#"{"mcpServers":{"docs":{"command":"python3","system_mcp":true,"system_mcp_timeout":"super-secret-value"}}}"#,
    )
    .unwrap();
    let error = resolve_server_from_disk(&cwd, &global, "docs").unwrap_err();
    let text = error.to_string();
    assert!(
        matches!(error, DiskConfigError::InvalidFile { .. }),
        "{text}"
    );
    assert!(!text.contains("super-secret-value"), "{text}");
}
