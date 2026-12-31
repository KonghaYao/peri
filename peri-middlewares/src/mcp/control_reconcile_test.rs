//! Reconcile-after-persist pool behavior (§8).
use super::Arc;
use super::ClientStatus;
use super::HashMap;
use super::McpClientPool;
use super::McpControlRequest;
use super::McpControlStatus;
use super::McpReconcileOutcomeKind;
use super::Ordering;
use crate::mcp::config::ConfigSource;
use crate::mcp::config::McpCachePolicy;
use crate::mcp::task_scope::McpTaskOwner;
use crate::mcp::McpInitStatus;
use peri_acp_types::mcp_control::McpReconcileTarget;
use peri_acp_types::plugin::McpRegistryInputDecl;
use peri_acp_types::plugin::McpRegistryInstallRef;
use peri_acp_types::plugin::McpRegistryProvenance;
use peri_acp_types::plugin::McpServerConfig;
use serde_json::json;

fn pool_fixture() -> (McpTaskOwner, Arc<McpClientPool>, tempfile::TempDir) {
    let (owner, spawner) = McpTaskOwner::new();
    let mut pool = McpClientPool::new_empty_with_cache_policy(McpCachePolicy::Disabled);
    pool.task_spawner = spawner;
    let cwd = tempfile::tempdir().unwrap();
    pool.bind_execution_cwd(cwd.path()).unwrap();
    *pool.init_status.write() = McpInitStatus::Ready { total: 0 };
    (owner, Arc::new(pool), cwd)
}

fn python_echo_config() -> McpServerConfig {
    let script = r#"
import json, os, sys
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req:
        continue
    method = req.get('method')
    if method == 'initialize':
        result = {'protocolVersion':'2025-03-26','capabilities':{'tools':{},'resources':{}},'serverInfo':{'name':'reconcile-fixture','version':'1'}}
    elif method == 'tools/list':
        result = {'tools':[{'name':'echo','description':'fixture','inputSchema':{'type':'object','properties':{}}}]}
    elif method == 'tools/call':
        result = {'content':[{'type':'text','text':str(os.getpid())}],'isError':False}
    elif method == 'resources/list':
        result = {'resources':[]}
    elif method == 'resources/templates/list':
        result = {'resourceTemplates':[]}
    elif method == 'ping':
        result = {}
    else:
        print(json.dumps({'jsonrpc':'2.0','id':req['id'],'error':{'code':-32601,'message':'Method not found'}}), flush=True)
        continue
    print(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':result}), flush=True)
"#;
    McpServerConfig {
        events: None,
        command: Some(if cfg!(windows) { "python" } else { "python3" }.into()),
        args: Some(vec!["-u".into(), "-c".into(), script.into()]),
        env: Some(HashMap::new()),
        url: None,
        headers: None,
        oauth: None,
        disabled: None,
        dynamic: false,
        subscriptions: None,
        system_mcp: None,
        system_mcp_tools: None,
        system_mcp_timeout: None,
        defer_loading: None,
        source: Some(ConfigSource::Global(std::path::PathBuf::from(
            "settings.json",
        ))),
        workspace_path: None,
        allowed_tools: None,
        x_registry: None,
    }
}

fn reconcile_upsert(
    name: &str,
    operation_id: &str,
    config: McpServerConfig,
    project_shadowed: bool,
) -> McpControlRequest {
    McpControlRequest::Reconcile {
        session_id: "s1".into(),
        server_name: name.into(),
        operation_id: operation_id.into(),
        target: McpReconcileTarget::Upsert {
            config,
            project_shadowed,
        },
    }
}

fn reconcile_remove(name: &str, operation_id: &str) -> McpControlRequest {
    McpControlRequest::Reconcile {
        session_id: "s1".into(),
        server_name: name.into(),
        operation_id: operation_id.into(),
        target: McpReconcileTarget::Remove,
    }
}

#[tokio::test]
async fn reconcile_install_makes_tools_visible() {
    let (mut owner, pool, _cwd) = pool_fixture();
    let source = super::catalog_source(pool.clone(), "s1", None);
    let before = source.snapshot();
    let response = pool
        .clone()
        .control_mcp(reconcile_upsert(
            "docs",
            "op-install-1",
            python_echo_config(),
            false,
        ))
        .await
        .unwrap();
    assert_eq!(response.status, McpControlStatus::Connected);
    assert_eq!(
        response.apply.as_ref().unwrap().outcome,
        McpReconcileOutcomeKind::Installed
    );
    let after = source.snapshot();
    assert!(after.generation > before.generation);
    assert!(after
        .tools
        .iter()
        .any(|tool| tool.mcp_tool_name() == Some("echo")));
    pool.begin_shutdown();
    assert_eq!(
        owner.shutdown().await,
        super::super::task_scope::McpTaskShutdownReport::Complete
    );
    assert!(pool.shutdown().await.is_complete());
}

#[tokio::test]
async fn reconcile_replace_isolates_old_generation_handles() {
    let (mut owner, pool, _cwd) = pool_fixture();
    let source = super::catalog_source(pool.clone(), "s1", None);
    pool.clone()
        .control_mcp(reconcile_upsert(
            "docs",
            "op-a",
            python_echo_config(),
            false,
        ))
        .await
        .unwrap();
    let first_pid = pool
        .call_instance_tool("docs", "echo", json!({}), None)
        .await
        .unwrap();
    let old_handle = pool.client("docs").unwrap();
    let connected = source.snapshot();
    let old_tool = connected
        .tools
        .iter()
        .find(|tool| tool.mcp_tool_name() == Some("echo"))
        .unwrap()
        .clone();

    let replaced = pool
        .clone()
        .control_mcp(reconcile_upsert(
            "docs",
            "op-b",
            python_echo_config(),
            false,
        ))
        .await
        .unwrap();
    assert_eq!(
        replaced.apply.as_ref().unwrap().outcome,
        McpReconcileOutcomeKind::Replaced
    );
    assert_eq!(replaced.status, McpControlStatus::Connected);
    assert!(!old_handle.call_gate.is_open());
    let mut dispatched = true;
    let mut context = peri_agent::tools::ToolContext::new(&[], ".");
    context.mcp_dispatch_started = Some(&mut dispatched);
    let error = old_tool.invoke(json!({}), context).await.unwrap_err();
    assert!(!dispatched, "a retired handle cannot reach the server");
    assert!(matches!(
        error.downcast_ref::<super::super::ToolCallError>(),
        Some(super::super::ToolCallError::Unavailable { .. })
    ));
    let next_pid = pool
        .call_instance_tool("docs", "echo", json!({}), None)
        .await
        .unwrap();
    assert_ne!(first_pid, next_pid);
    assert!(!Arc::ptr_eq(&old_handle, &pool.client("docs").unwrap()));

    let retry = pool
        .clone()
        .control_mcp(reconcile_upsert(
            "docs",
            "op-b",
            python_echo_config(),
            false,
        ))
        .await
        .unwrap();
    assert_eq!(
        retry.apply.as_ref().unwrap().outcome,
        McpReconcileOutcomeKind::AlreadyApplied
    );

    pool.begin_shutdown();
    assert_eq!(
        owner.shutdown().await,
        super::super::task_scope::McpTaskShutdownReport::Complete
    );
    assert!(pool.shutdown().await.is_complete());
}

#[tokio::test]
async fn reconcile_uninstall_removes_tools_and_entry() {
    let (mut owner, pool, _cwd) = pool_fixture();
    let source = super::catalog_source(pool.clone(), "s1", None);
    pool.clone()
        .control_mcp(reconcile_upsert(
            "docs",
            "op-install",
            python_echo_config(),
            false,
        ))
        .await
        .unwrap();
    assert!(!source.snapshot().tools.is_empty());

    let removed = pool
        .clone()
        .control_mcp(reconcile_remove("docs", "op-uninstall"))
        .await
        .unwrap();
    assert_eq!(removed.status, McpControlStatus::Stopped);
    assert_eq!(
        removed.apply.as_ref().unwrap().outcome,
        McpReconcileOutcomeKind::Removed
    );
    assert!(!pool.configs.read().contains_key("docs"));
    assert!(pool.client("docs").is_none());
    assert!(source.snapshot().tools.is_empty());

    let retry = pool
        .clone()
        .control_mcp(reconcile_remove("docs", "op-uninstall"))
        .await
        .unwrap();
    assert_eq!(
        retry.apply.as_ref().unwrap().outcome,
        McpReconcileOutcomeKind::AlreadyApplied
    );

    pool.begin_shutdown();
    assert_eq!(
        owner.shutdown().await,
        super::super::task_scope::McpTaskShutdownReport::Complete
    );
    assert!(pool.shutdown().await.is_complete());
}

#[tokio::test]
async fn missing_dependencies_do_not_spin_reconnect() {
    let (_owner, pool, _cwd) = pool_fixture();
    let mut config = python_echo_config();
    config.command = Some("must-not-start".into());
    config.args = Some(vec![]);
    config.env = Some(HashMap::from([(
        "SEARCH_TOKEN".into(),
        "${SEARCH_TOKEN}".into(),
    )]));
    config.x_registry = Some(McpRegistryProvenance {
        registry: "https://registry.example.org".into(),
        name: "org.example/search".into(),
        version: "1.0.0".into(),
        install: McpRegistryInstallRef::Npm {
            registry_base_url: "https://npm.example.org/".into(),
            identifier: "@example/search-mcp".into(),
            version: "1.0.0".into(),
        },
        inputs: vec![McpRegistryInputDecl {
            env: "SEARCH_TOKEN".into(),
            target: "/env/SEARCH_TOKEN".into(),
            required: true,
            secret: true,
        }],
    });

    // Ensure the required env is absent for this process.
    std::env::remove_var("SEARCH_TOKEN");

    let response = pool
        .clone()
        .control_mcp(reconcile_upsert("search", "op-missing", config, false))
        .await
        .unwrap();
    assert_eq!(response.status, McpControlStatus::Idle);
    assert_eq!(
        response.apply.as_ref().unwrap().outcome,
        McpReconcileOutcomeKind::MissingDependencies
    );
    assert!(pool.server_slot("search").stopped.load(Ordering::Acquire));
    assert!(pool.spawn_reconnect("search".into()).is_err());
    let handle = pool.client("search").unwrap();
    assert!(matches!(
        &handle.status,
        ClientStatus::Skipped(reason) if reason.contains("SEARCH_TOKEN")
    ));
    assert!(pool.configs.read().contains_key("search"));
}

#[tokio::test]
async fn project_shadowed_global_save_does_not_stop_project_instance() {
    let (mut owner, pool, _cwd) = pool_fixture();
    let mut live = python_echo_config();
    live.source = Some(ConfigSource::Project(std::path::PathBuf::from(".mcp.json")));
    pool.clone()
        .control_mcp(reconcile_upsert("docs", "op-project", live.clone(), false))
        .await
        .unwrap();
    let before = pool.client("docs").unwrap();
    let before_gen = pool.catalog_generation.load(Ordering::Acquire);

    let mut global_candidate = python_echo_config();
    global_candidate.command = Some("must-not-replace".into());
    global_candidate.source = Some(ConfigSource::Global(std::path::PathBuf::from(
        "settings.json",
    )));
    let shadowed = pool
        .clone()
        .control_mcp(reconcile_upsert(
            "docs",
            "op-global-shadowed",
            global_candidate,
            true,
        ))
        .await
        .unwrap();
    assert_eq!(shadowed.status, McpControlStatus::Idle);
    assert_eq!(
        shadowed.apply.as_ref().unwrap().outcome,
        McpReconcileOutcomeKind::ProjectShadowed
    );
    assert!(before.call_gate.is_open());
    assert!(Arc::ptr_eq(&before, &pool.client("docs").unwrap()));
    assert_eq!(
        pool.configs.read().get("docs").unwrap().source,
        Some(ConfigSource::Project(std::path::PathBuf::from(".mcp.json")))
    );
    assert_eq!(pool.catalog_generation.load(Ordering::Acquire), before_gen);

    pool.begin_shutdown();
    assert_eq!(
        owner.shutdown().await,
        super::super::task_scope::McpTaskShutdownReport::Complete
    );
    assert!(pool.shutdown().await.is_complete());
}

#[tokio::test]
async fn dynamic_reconcile_is_discoverable_without_connecting() {
    let (_owner, pool, _cwd) = pool_fixture();
    let mut config = python_echo_config();
    config.dynamic = true;
    let response = pool
        .clone()
        .control_mcp(reconcile_upsert("lazy", "op-dynamic", config, false))
        .await
        .unwrap();
    assert_eq!(response.status, McpControlStatus::Idle);
    assert_eq!(
        response.apply.as_ref().unwrap().outcome,
        McpReconcileOutcomeKind::DeferredDynamic
    );
    assert!(pool.client("lazy").is_none());
    let loaders = crate::mcp::loader::dynamic_loader_tools(&pool, Some("s1"));
    assert_eq!(loaders.len(), 1);
}
