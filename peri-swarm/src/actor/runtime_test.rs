//! Remote/local dispatch for a child's session store (S6b).
//!
//! The remote branch needs a live PostgreSQL server (verified in S6b2); these
//! tests only pin the refusal to degrade: a half-configured remote identity must
//! not fall back to the local SQLite file, and an injected deployment handle is
//! used as-is without opening anything.

use std::path::PathBuf;
use std::sync::Arc;

use peri_acp_types::session_resources::SessionResources;
use peri_resources::Resources;
use uuid::Uuid;

use super::session_open::resolve_session_resources;
use super::{ChildConfig, ChildError, SessionStoreDeployment};

#[test]
fn swarm_refuses_a_host_without_the_schema_two_echo() {
    use serde_json::{json, Value};
    for version in [None, Some(json!(1)), Some(json!("2")), Some(Value::Null)] {
        let mut response =
            json!({"protocolVersion":2,"capabilities":{"_meta":{"peri.extensions":true}}});
        if let Some(value) = version {
            response["capabilities"]["_meta"]["peri.eventSchema"] = value;
        }
        assert!(
            matches!(super::validate_event_schema(&response), Err(ChildError::Local(error))
            if error.contains("unsupported_peri_event_schema") && error.contains("supported: [2]"))
        );
        response["capabilities"]["_meta"]["peri.eventSchema"] = json!(2);
        super::validate_event_schema(&response).unwrap();
    }
}

fn config(
    machine_id: Option<Uuid>,
    workspace_root: Option<PathBuf>,
    session_store: SessionStoreDeployment,
    session_resources: Option<Arc<dyn SessionResources>>,
) -> ChildConfig {
    ChildConfig {
        capability_profile: super::DeploymentCapabilityProfile::ClusterClosed,
        cwd: PathBuf::from("/tmp/peri-swarm-runtime-test"),
        session_store,
        machine_id,
        workspace_root,
        settings_json: None,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        workspace: None,
        artifacts_mcp: None,
        root_session_id: "0192f0c4-0000-7000-8000-000000000002".to_owned(),
        session_resources,
    }
}

fn blocking_local_store(directory: &std::path::Path) -> SessionStoreDeployment {
    // The parent is a regular file, so opening `<file>/…` fails on every
    // platform if the resolver ignored the injected handle.
    let blocker = directory.join("not-a-directory");
    std::fs::write(&blocker, b"blocker").expect("write the blocking file");
    SessionStoreDeployment::local_path(blocker.join("peri-swarm-injected.db"))
}

async fn shared_local_resources(path: PathBuf) -> Arc<dyn SessionResources> {
    Resources::open_deployment(&SessionStoreDeployment::local_path(path))
        .await
        .expect("open the shared local store")
        .into_parts()
        .0
}

async fn expect_partial_identity_error(
    machine_id: Option<Uuid>,
    workspace_root: Option<PathBuf>,
    session_resources: Option<Arc<dyn SessionResources>>,
) {
    let error = resolve_session_resources(&config(
        machine_id,
        workspace_root,
        SessionStoreDeployment::default_local(),
        session_resources,
    ))
    .await
    .expect_err("a partial remote identity must not open any store");
    match error {
        ChildError::Local(message) => {
            assert!(message.contains("machine_id"), "{message}");
            assert!(message.contains("workspace_root"), "{message}");
            assert!(message.contains("refusing"), "{message}");
        }
        other => panic!("expected a local configuration error, got {other:?}"),
    }
}

#[tokio::test]
async fn machine_id_without_workspace_root_is_an_explicit_error() {
    expect_partial_identity_error(Some(Uuid::now_v7()), None, None).await;
}

#[tokio::test]
async fn workspace_root_without_machine_id_is_an_explicit_error() {
    expect_partial_identity_error(None, Some(PathBuf::from("/tmp/root")), None).await;
}

#[tokio::test]
async fn a_half_configured_identity_still_fails_closed_with_an_injected_handle() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared = shared_local_resources(tmp.path().join("shared.db")).await;
    expect_partial_identity_error(Some(Uuid::now_v7()), None, Some(shared.clone())).await;
    expect_partial_identity_error(None, Some(PathBuf::from("/tmp/root")), Some(shared)).await;
}

#[tokio::test]
async fn an_injected_handle_is_used_without_opening_a_store_and_has_no_close_right() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared = shared_local_resources(tmp.path().join("shared.db")).await;
    let resolved = resolve_session_resources(&config(
        None,
        None,
        blocking_local_store(tmp.path()),
        Some(Arc::clone(&shared)),
    ))
    .await
    .expect("the injected handle is used as-is");
    assert!(
        Arc::ptr_eq(&resolved.resources, &shared),
        "the child must receive the deployment's exact facade"
    );
    assert!(
        resolved.shutdown.is_none(),
        "a child never owns the shared store's close right"
    );
}

#[tokio::test]
async fn local_mode_without_injection_still_opens_one_store_per_child() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let first = resolve_session_resources(&config(
        None,
        None,
        SessionStoreDeployment::local_path(tmp.path().join("first.db")),
        None,
    ))
    .await
    .expect("open the first local store");
    let second = resolve_session_resources(&config(
        None,
        None,
        SessionStoreDeployment::local_path(tmp.path().join("second.db")),
        None,
    ))
    .await
    .expect("open the second local store");
    assert!(
        !Arc::ptr_eq(&first.resources, &second.resources),
        "without injection each child still opens its own store"
    );
    assert!(first.shutdown.is_some());
    assert!(second.shutdown.is_some());
}

// ── S8a2: `session/new.mcpServers` wire shape ───────────────────────────────

use serde_json::{json, Value};

use crate::domain::{McpHeader, McpToolKind, McpToolSpec};
use crate::sandbox::SandboxMcpBinding;

use super::{
    session_new_params, session_resume_params, ArtifactsMcpBinding, SessionEntry,
    META_ALLOWED_TOOLS, META_DEFER_LOADING, META_EXTRA, META_REQUIRE_APPROVAL,
};

fn declared_tools() -> Vec<McpToolSpec> {
    let mut extra = serde_json::Map::new();
    extra.insert("defer_loading".to_owned(), json!(true));
    vec![
        McpToolSpec {
            kind: McpToolKind::Mcp,
            server_label: "deepwiki".to_owned(),
            server_url: "https://mcp.example.test/mcp".to_owned(),
            headers: vec![
                McpHeader {
                    name: "Authorization".to_owned(),
                    value: "Bearer caller".to_owned(),
                },
                McpHeader {
                    name: "X-Tenant".to_owned(),
                    value: "acme".to_owned(),
                },
            ],
            require_approval: Some(json!({"never": {"tool_names": ["read_wiki"]}})),
            allowed_tools: Some(json!(["read_wiki", "search"])),
            extra,
        },
        McpToolSpec::new("plain", "http://127.0.0.1:1/mcp"),
    ]
}

#[test]
fn declared_tools_become_http_servers_with_every_openai_field_in_meta() {
    let params = session_new_params(
        "/tmp/ws",
        json!({"peri.rootSessionId": "0192f0c4-0000-7000-8000-000000000002"}),
        None,
        None,
        &declared_tools(),
    );

    assert_eq!(
        params["mcpServers"],
        json!([
            {
                "type": "http",
                "name": "deepwiki",
                "url": "https://mcp.example.test/mcp",
                "headers": [
                    {"name": "Authorization", "value": "Bearer caller"},
                    {"name": "X-Tenant", "value": "acme"},
                ],
                "_meta": {
                    META_REQUIRE_APPROVAL: {"never": {"tool_names": ["read_wiki"]}},
                    META_ALLOWED_TOOLS: ["read_wiki", "search"],
                    META_DEFER_LOADING: true,
                    META_EXTRA: {"defer_loading": true},
                },
            },
            {
                "type": "http",
                "name": "plain",
                "url": "http://127.0.0.1:1/mcp",
                "headers": [],
            },
        ])
    );
    assert_eq!(
        params["_meta"],
        json!({"peri.rootSessionId": "0192f0c4-0000-7000-8000-000000000002"}),
        "the session meta block is unchanged by the injection"
    );
    assert_eq!(params["cwd"], json!("/tmp/ws"));
}

#[test]
fn defer_loading_is_carried_explicitly_and_extra_stays_faithful() {
    fn tool_with_extra(extra: Value) -> McpToolSpec {
        let mut spec = McpToolSpec::new("alpha", "https://mcp.example.test/mcp");
        spec.extra = extra.as_object().cloned().unwrap_or_default();
        spec
    }
    let params = session_new_params(
        "/tmp/ws",
        json!({"peri.rootSessionId": "0192f0c4-0000-7000-8000-000000000002"}),
        None,
        None,
        &[
            tool_with_extra(json!({"defer_loading": false})),
            McpToolSpec::new("plain", "http://127.0.0.1:1/mcp"),
        ],
    );
    let servers = params["mcpServers"].as_array().expect("mcpServers");
    assert_eq!(
        servers[0]["_meta"][META_DEFER_LOADING],
        json!(false),
        "显式键是宿主唯一权威"
    );
    assert_eq!(
        servers[0]["_meta"][META_EXTRA],
        json!({"defer_loading": false}),
        "`peri.openai.extra` 必须保持 canonical 形状不变"
    );
    assert!(
        servers[1]["_meta"].get(META_DEFER_LOADING).is_none(),
        "未声明 `defer_loading` 不得凭空出现显式键"
    );
}

#[test]
fn non_boolean_defer_loading_in_extra_is_not_forwarded_as_the_authority() {
    let mut spec = McpToolSpec::new("alpha", "https://mcp.example.test/mcp");
    spec.extra
        .insert("defer_loading".to_owned(), json!("false"));
    let params = session_new_params(
        "/tmp/ws",
        json!({"peri.rootSessionId": "0192f0c4-0000-7000-8000-000000000002"}),
        None,
        None,
        &[spec],
    );
    let entry = &params["mcpServers"][0];
    assert!(
        entry["_meta"].get(META_DEFER_LOADING).is_none(),
        "非布尔的 extra 值不得被提升为显式权威键"
    );
    assert_eq!(
        entry["_meta"][META_EXTRA],
        json!({"defer_loading": "false"}),
        "extra 仍按原样保真"
    );
}

#[test]
fn no_declaration_keeps_session_new_without_the_mcp_servers_key() {
    let params = session_new_params(
        "/tmp/ws",
        json!({"peri.rootSessionId": "0192f0c4-0000-7000-8000-000000000002"}),
        None,
        None,
        &[],
    );
    assert_eq!(
        params,
        json!({
            "cwd": "/tmp/ws",
            "_meta": {"peri.rootSessionId": "0192f0c4-0000-7000-8000-000000000002"},
        }),
        "no tools must keep the S4 request byte-identical"
    );
}

// ── 历史行的 `allowed_tools`：可解释则原样转发，否则 fail-closed 降级 ──────────

fn params_for_one_tool(allowed_tools: Value) -> Value {
    let mut spec = McpToolSpec::new("alpha", "https://mcp.example.test/mcp");
    spec.allowed_tools = Some(allowed_tools);
    session_new_params("/tmp/ws", json!({}), None, None, &[spec])
}

#[test]
fn interpretable_stored_allowed_tools_are_forwarded_verbatim() {
    for declared in [
        json!([]),
        json!(["lookup", "search"]),
        json!({"tool_names": ["lookup"]}),
        json!({}),
        json!({"read_only": false}),
    ] {
        let params = params_for_one_tool(declared.clone());
        assert_eq!(
            params["mcpServers"][0]["_meta"][META_ALLOWED_TOOLS], declared,
            "stored declarations are forwarded byte-faithfully"
        );
    }
}

#[test]
fn uninterpretable_stored_allowed_tools_fall_back_to_an_empty_list() {
    for declared in [
        json!({"mode": "filter"}),
        json!({"read_only": true}),
        json!("read"),
        json!(["lookup", 1]),
    ] {
        let tool = {
            let mut spec = McpToolSpec::new("alpha", "https://mcp.example.test/mcp");
            spec.allowed_tools = Some(declared.clone());
            spec
        };
        // The row itself is never rewritten: only the forwarded value degrades.
        assert_eq!(tool.allowed_tools.as_ref(), Some(&declared));
        let params = session_new_params("/tmp/ws", json!({}), None, None, &[tool]);
        assert_eq!(
            params["mcpServers"][0]["_meta"][META_ALLOWED_TOOLS],
            json!([]),
            "an uninterpretable stored declaration must fail closed: {declared}"
        );
    }
}

#[test]
fn workspace_binding_becomes_the_first_single_http_server() {
    let binding = SandboxMcpBinding {
        logical_env_id: "env_01".to_owned(),
        sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
        workspace_path: PathBuf::from(
            "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
        ),
        mcp_url: "http://127.0.0.1:8081/sandboxes/env_01/mcp".to_owned(),
        token: Some("outer-secret".to_owned()),
    };
    let params = session_new_params(
        "/tmp/ws",
        json!({"peri.rootSessionId": "0192f0c4-0000-7000-8000-000000000002"}),
        Some(&binding),
        None,
        &declared_tools(),
    );
    let servers = params["mcpServers"].as_array().expect("mcpServers");
    assert_eq!(servers.len(), 3);
    assert_eq!(
        servers[0],
        json!({
            "type": "http",
            "name": "workspace",
            "url": "http://127.0.0.1:8081/sandboxes/env_01/mcp",
            "headers": [{"name": "Authorization", "value": "Bearer outer-secret"}],
            "_meta": {
                "peri.swarmSandbox": true,
                "peri.workspacePath": "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
            },
        })
    );
    assert_eq!(servers[1]["name"], json!("deepwiki"));
    assert_eq!(servers[2]["name"], json!("plain"));
}

#[test]
fn the_workspace_entry_addresses_the_configured_bridge_url_with_the_outer_bearer() {
    // The compose-network spelling: the gateway reaches the sandbox service by
    // DNS name, never through a host path.
    let binding = SandboxMcpBinding {
        logical_env_id: "env_01".to_owned(),
        sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
        workspace_path: PathBuf::from(
            "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
        ),
        mcp_url: "http://peri-sandbox:8081/sandboxes/env_01/mcp".to_owned(),
        token: Some("outer-secret".to_owned()),
    };
    let params = session_new_params("/srv/peri-swarm", json!({}), Some(&binding), None, &[]);

    assert_eq!(
        params["mcpServers"],
        json!([{
            "type": "http",
            "name": "workspace",
            "url": "http://peri-sandbox:8081/sandboxes/env_01/mcp",
            "headers": [{"name": "Authorization", "value": "Bearer outer-secret"}],
            "_meta": {
                "peri.swarmSandbox": true,
                "peri.workspacePath": "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
            },
        }])
    );

    // The binding path rides only in `_meta` as the sandbox-visible root: the
    // entry carries no top-level cwd/workspacePath, and no gateway host path.
    let entry = &params["mcpServers"][0];
    assert_eq!(entry["url"], json!(binding.mcp_url));
    assert_eq!(
        entry["_meta"]["peri.workspacePath"],
        json!(binding.workspace_path.display().to_string()),
        "the host must receive the binding path verbatim"
    );
    assert!(entry.get("cwd").is_none(), "{entry}");
    assert!(entry.get("workspacePath").is_none(), "{entry}");
    assert!(!entry.to_string().contains("/srv/peri-swarm"), "{entry}");
}

#[test]
fn a_workspace_binding_without_outer_token_omits_authorization() {
    let binding = SandboxMcpBinding {
        logical_env_id: "env_02".to_owned(),
        sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
        workspace_path: PathBuf::from(
            "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
        ),
        mcp_url: "http://127.0.0.1:8081/sandboxes/env_02/mcp".to_owned(),
        token: None,
    };
    let params = session_new_params("/tmp/ws", json!({}), Some(&binding), None, &[]);
    assert_eq!(
        params["mcpServers"],
        json!([{
            "type": "http",
            "name": "workspace",
            "url": "http://127.0.0.1:8081/sandboxes/env_02/mcp",
            "headers": [],
            "_meta": {
                "peri.swarmSandbox": true,
                "peri.workspacePath": "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
            },
        }])
    );
}

// ── internal `swarm_artifacts` MCP injection ────────────────────────────────

fn artifacts_binding() -> (ArtifactsMcpBinding, String) {
    let key = crate::artifacts::ArtifactMcpKey::derive_from_secret(b"runtime-test-secret");
    let logical_id = crate::domain::LogicalId::parse("agent-runtime").expect("logical id");
    let token = key.mint(&logical_id, "root-a");
    let rendered = token.as_str().to_owned();
    (
        ArtifactsMcpBinding {
            url: "http://127.0.0.1:44001/v1/internal/artifacts/mcp".to_owned(),
            token,
        },
        rendered,
    )
}

#[test]
fn artifacts_binding_is_injected_after_the_workspace_and_before_caller_tools() {
    let (binding, token) = artifacts_binding();
    let workspace = SandboxMcpBinding {
        logical_env_id: "env_04".to_owned(),
        sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
        workspace_path: PathBuf::from(
            "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
        ),
        mcp_url: "http://127.0.0.1:8081/sandboxes/env_04/mcp".to_owned(),
        token: None,
    };
    let params = session_new_params(
        "/tmp/ws",
        json!({}),
        Some(&workspace),
        Some(&binding),
        &declared_tools(),
    );
    let servers = params["mcpServers"].as_array().expect("mcpServers");
    assert_eq!(servers.len(), 4);
    assert_eq!(servers[0]["name"], json!("workspace"));
    assert_eq!(
        servers[1],
        json!({
            "type": "http",
            "name": "swarm_artifacts",
            "url": "http://127.0.0.1:44001/v1/internal/artifacts/mcp",
            "headers": [{"name": "Authorization", "value": format!("Bearer {token}")}],
        })
    );
    assert_eq!(servers[2]["name"], json!("deepwiki"));
    assert_eq!(servers[3]["name"], json!("plain"));
}

#[test]
fn session_resume_rebuilds_the_artifacts_server_with_the_current_binding() {
    let (binding, token) = artifacts_binding();
    for entry in [SessionEntry::Resume, SessionEntry::Interrupted] {
        let params = session_resume_params(
            entry,
            "/tmp/ws",
            "0192f0c4-0000-7000-8000-000000000002",
            None,
            Some(&binding),
            &[],
        );
        assert_eq!(
            params["mcpServers"],
            json!([{
                "type": "http",
                "name": "swarm_artifacts",
                "url": "http://127.0.0.1:44001/v1/internal/artifacts/mcp",
                "headers": [{"name": "Authorization", "value": format!("Bearer {token}")}],
            }])
        );
    }
}

// ── S9a4b: `session/resume` reattach wire shape ───────────────────────────────

#[test]
fn reattach_resumes_the_persisted_id_with_the_same_servers_and_no_new_meta() {
    let binding = SandboxMcpBinding {
        logical_env_id: "env_03".to_owned(),
        sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
        workspace_path: PathBuf::from(
            "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
        ),
        mcp_url: "http://127.0.0.1:8081/sandboxes/env_03/mcp".to_owned(),
        token: Some("outer-secret".to_owned()),
    };
    let params = session_resume_params(
        SessionEntry::Resume,
        "/tmp/ws",
        "0192f0c4-0000-7000-8000-000000000002",
        Some(&binding),
        None,
        &declared_tools(),
    );

    assert_eq!(
        params["sessionId"],
        json!("0192f0c4-0000-7000-8000-000000000002"),
        "reattach must reuse the persisted root session id"
    );
    assert_eq!(params["replayFrom"], json!({"type":"start"}));
    assert_eq!(params["cwd"], json!("/tmp/ws"));
    assert_eq!(
        params.get("_meta"),
        None,
        "session/resume has no rootSessionId/instructions meta: identity comes from sessionId"
    );
    let servers = params["mcpServers"].as_array().expect("mcpServers");
    assert_eq!(servers.len(), 3);
    assert_eq!(servers[0]["name"], json!("workspace"));
    assert_eq!(
        servers[0]["_meta"],
        json!({
            "peri.swarmSandbox": true,
            "peri.workspacePath": "/var/lib/peri-sandbox/s/sbx_0123456789abcdef0123456789abcdef/workspace",
        }),
        "the internal workspace entry is rebuilt identically"
    );
    assert_eq!(servers[1]["name"], json!("deepwiki"));
    assert_eq!(servers[2]["name"], json!("plain"));
}

#[test]
fn interrupted_turn_resumes_without_historical_replay() {
    let params = session_resume_params(
        SessionEntry::Interrupted,
        "/tmp/ws",
        "0192f0c4-0000-7000-8000-000000000002",
        None,
        None,
        &[],
    );
    assert_eq!(
        params,
        json!({
            "sessionId": "0192f0c4-0000-7000-8000-000000000002",
            "cwd": "/tmp/ws",
        })
    );
}

#[test]
fn child_config_debug_reports_presence_without_exposing_configuration() {
    use crate::domain::{McpHeader, McpToolSpec};
    let mut cfg = config(None, None, SessionStoreDeployment::default_local(), None);
    cfg.settings_json = Some(r#"{"api_key":"sensitive-key"}"#.to_owned());
    cfg.instructions = Some("sensitive-instructions".to_owned());
    cfg.model = Some("sensitive-model".to_owned());
    let mut tool = McpToolSpec::new("sensitive-label", "https://example.org/?key=sensitive");
    tool.headers.push(McpHeader {
        name: "authorization".to_owned(),
        value: "sensitive-token".to_owned(),
    });
    cfg.mcp_tools.push(tool);
    let (binding, token) = artifacts_binding();
    cfg.artifacts_mcp = Some(binding);
    let debug = format!("{cfg:?}");
    assert!(!debug.contains("sensitive"));
    assert!(!debug.contains(&token));
    assert!(debug.contains("mcp_tool_count: 1"));
    assert!(debug.contains("has_settings_json: true"));
    assert!(debug.contains("has_instructions: true"));
    assert!(debug.contains("has_artifacts_mcp: true"));
}

/// Use a real local store and an unreachable model endpoint. These tests
/// exercise ACP initialization and session creation without submitting a prompt.
fn offline_config(tmp: &tempfile::TempDir) -> ChildConfig {
    let cwd = tmp.path().canonicalize().unwrap();
    let mut cfg = config(
        None,
        None,
        SessionStoreDeployment::local_path(cwd.join("threads.db")),
        None,
    );
    cfg.cwd = cwd;
    cfg.settings_json = Some(json!({
        "config": {
            "active_alias":"sonnet",
            "providers":[{"id":"offline", "type":"openai", "apiKey":"unused", "baseUrl":"http://127.0.0.1:1/v1"}],
            "profiles":{"sonnet":{"provider":"offline","model":"stub-model"}}
        }
    }).to_string());
    cfg
}

#[tokio::test]
async fn interactive_mini_serves_native_acp_without_granting_gateway_root_ids() {
    use parking_lot::RwLock;
    use peri_acp::host::assemble::HostAssemblyInput;
    use peri_acp::provider::LlmProvider;
    use peri_acp::transport::AcpTransport;
    use peri_acp_types::permission::{PermissionMode, SharedPermissionMode};

    let tmp = tempfile::tempdir().unwrap();
    let cfg = offline_config(&tmp);
    let source = super::build_config_source(&cfg).unwrap();
    let resources = resolve_session_resources(&cfg).await.unwrap();
    let input = HostAssemblyInput {
        provider: LlmProvider::from_source(&source).unwrap(),
        peri_config: Arc::new(RwLock::new(source.loaded_merged())),
        config_source: source,
        permission_mode: SharedPermissionMode::new(PermissionMode::Default),
        session_resources: resources.resources,
        workspace_id: None,
        session_store_shutdown: Some(Box::new(resources.shutdown.unwrap())),
        cwd: cfg.cwd.to_str().unwrap().to_owned(),
        bare: false,
        workspace_remote: false,
        lazy_workspace: false,
        drive_cron_tick: true,
        builtin_assembly_mode: None,
        workspace_input: None,
        workspace_resources: None,
        workflow_input: None,
        builtin_closed: Default::default(),
        skills_face_closed: false,
        plugin_face_closed: false,
        prepared_plugins: None,
        session_mcp_servers: None,
        // Even a caller handing in managed defaults cannot reserve root IDs.
        reserved_root_session_id: true,
    };
    let (client, mut host) = super::spawn_interactive_mini(input, None).await.unwrap();
    let client = Arc::new(client);
    super::AcpChild::for_test(client.clone(), "")
        .initialize()
        .await
        .unwrap();
    let reserved = json!({"cwd":cfg.cwd, "_meta":{"peri.rootSessionId":cfg.root_session_id}});
    let error = client
        .send_request("session/new", reserved)
        .await
        .unwrap_err();
    assert_eq!(error.code, -32602);
    assert!(error.message.contains("peri.rootSessionId is not enabled"));

    let created = client
        .send_request("session/new", json!({"cwd":cfg.cwd}))
        .await
        .unwrap();
    let id = created["sessionId"].as_str().unwrap();
    let cron = client
        .send_request("cron/list", json!({"sessionId":id}))
        .await;
    client.close();
    assert!(host.shutdown().await.is_complete());
    assert_eq!(cron.unwrap()["jobs"], json!([]));
}

#[tokio::test]
async fn mini_and_cluster_open_different_session_capabilities_and_preserve_closures() {
    use super::{AcpChild, DeploymentCapabilityProfile, ItemLog};
    use crate::store::MemorySwarmStore;
    use peri_acp::transport::AcpTransport;

    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = offline_config(&tmp);
    for (profile, attach, local_enabled) in [
        (DeploymentCapabilityProfile::MiniFull, false, true),
        (DeploymentCapabilityProfile::ClusterClosed, true, false),
        (DeploymentCapabilityProfile::ClusterClosed, false, false),
        (DeploymentCapabilityProfile::MiniFull, true, false),
    ] {
        cfg.capability_profile = profile;
        if !attach {
            cfg.root_session_id = Uuid::now_v7().to_string();
        }
        let (tx, _rx) = tokio::sync::broadcast::channel(32);
        let log = Arc::new(ItemLog::new(
            "test",
            Arc::new(MemorySwarmStore::new()),
            tx,
            Arc::default(),
        ));
        let child = if attach {
            AcpChild::attach(cfg.clone(), log).await
        } else {
            AcpChild::spawn(cfg.clone(), log).await
        }
        .expect("open a session under the selected deployment");
        let params = json!({"sessionId":cfg.root_session_id});
        let listed = child.client.send_request("mcp/list", params.clone()).await;
        let cron = child.client.send_request("cron/list", params).await;
        assert!(child.shutdown().await.complete);
        let servers = listed.expect("query session MCP directory");
        let has_read = servers["servers"].as_array().unwrap().iter().any(|server| {
            server["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "Read"))
        });
        assert_eq!(
            has_read, local_enabled,
            "workspace presence with {profile:?}, attach={attach}"
        );
        if local_enabled {
            assert_eq!(cron.unwrap()["jobs"], json!([]));
        } else {
            assert_eq!(cron.unwrap_err().code, -32601);
        }
    }
}

#[tokio::test]
async fn wait_for_recovery_retry_classifies_blocked_as_failure_without_store_details() {
    use peri_acp::transport::mpsc::mpsc_transport_pair;
    use peri_acp::transport::types::IncomingMessage;
    use peri_acp::transport::AcpTransport as _;
    use serde_json::json;
    use tokio::sync::watch;

    let (client, server) = mpsc_transport_pair();
    let responder = tokio::spawn(async move {
        let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await else {
            panic!("expected session/resume request");
        };
        assert_eq!(method, "session/resume");
        server
            .send_response(
                id,
                Ok(json!({
                    "sessionId": "sess-recovery",
                    "_meta": {"peri.recovery": {
                        "status": "failed",
                        "enteredThreadId": "root",
                        "recovered": [],
                        "reused": [],
                        "skipped": [],
                        "failures": [],
                        "executionBlocked": true,
                        "error": {
                            "threadId": "root",
                            "kind": "corrupt",
                            "detail": "secret storage detail",
                            "executionBlocked": true
                        }
                    }}
                })),
            )
            .await
            .unwrap();
    });
    let (_terminal_tx, terminal) = watch::channel(false);
    let child = super::AcpChild {
        client: std::sync::Arc::new(client),
        host: tokio::sync::Mutex::new(None),
        reader: tokio::sync::Mutex::new(None),
        recovery_terminal: Some(terminal),
        retry_recovery: tokio::sync::Mutex::new(true),
        shutdown: tokio::sync::Mutex::new(None),
        session_id: "sess-recovery".to_owned(),
        cwd: "/tmp".to_owned(),
        session_resources: None,
        tasks: None,
        cancel_gates: tokio::sync::Mutex::new(std::collections::VecDeque::new()),
    };
    let wait = child.wait_for_recovery().await.expect("classified");
    assert_eq!(
        wait,
        super::RecoveryWait::Failed {
            reason: "execution_blocked:corrupt".to_owned()
        }
    );
    assert!(!format!("{wait:?}").contains("secret storage detail"));
    responder.await.unwrap();
}

#[tokio::test]
async fn wait_for_recovery_retry_keeps_waiting_when_root_is_recovered() {
    use peri_acp::transport::mpsc::mpsc_transport_pair;
    use peri_acp::transport::types::IncomingMessage;
    use peri_acp::transport::AcpTransport as _;
    use serde_json::json;
    use tokio::sync::watch;

    let (client, server) = mpsc_transport_pair();
    let (terminal_tx, terminal) = watch::channel(false);
    let responder = tokio::spawn(async move {
        let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await else {
            panic!("expected session/resume request");
        };
        assert_eq!(method, "session/resume");
        server
            .send_response(
                id,
                Ok(json!({
                    "sessionId": "sess-recovery",
                    "_meta": {"peri.recovery": {
                        "status": "ok",
                        "rootThreadId": "sess-recovery",
                        "enteredThreadId": "sess-recovery",
                        "recovered": ["sess-recovery"],
                        "reused": [],
                        "skipped": [],
                        "failures": [],
                        "executionBlocked": false
                    }}
                })),
            )
            .await
            .unwrap();
        terminal_tx.send(true).unwrap();
    });
    let child = super::AcpChild {
        client: std::sync::Arc::new(client),
        host: tokio::sync::Mutex::new(None),
        reader: tokio::sync::Mutex::new(None),
        recovery_terminal: Some(terminal),
        retry_recovery: tokio::sync::Mutex::new(true),
        shutdown: tokio::sync::Mutex::new(None),
        session_id: "sess-recovery".to_owned(),
        cwd: "/tmp".to_owned(),
        session_resources: None,
        tasks: None,
        cancel_gates: tokio::sync::Mutex::new(std::collections::VecDeque::new()),
    };
    assert_eq!(
        child.wait_for_recovery().await.expect("recovered"),
        super::RecoveryWait::Ready
    );
    responder.await.unwrap();
}

#[test]
fn dedicated_recovery_with_a_waiting_turn_is_blocked() {
    use peri_acp_types::recovery::{RecoveryView, RecoveryViewStatus};

    use super::host_open::classify_attach_recovery;
    use super::recovery_result::RecoveryVerdict;

    let recovered = RecoveryView {
        status: RecoveryViewStatus::Ok,
        root_thread_id: Some("root".to_owned()),
        entered_thread_id: "root".to_owned(),
        recovered: vec!["root".to_owned()],
        reused: Vec::new(),
        skipped: Vec::new(),
        failures: Vec::new(),
        error: None,
        execution_blocked: false,
    };
    assert_eq!(
        classify_attach_recovery(false, Some(&recovered), "root", true),
        RecoveryVerdict::Recovered
    );
    let blocked = classify_attach_recovery(true, Some(&recovered), "root", true);
    assert_eq!(
        blocked,
        RecoveryVerdict::Failed {
            reason: "execution_blocked:unsupported".to_owned(),
            blocked: true,
        }
    );
    assert!(blocked.blocked());
    assert_eq!(
        classify_attach_recovery(true, None, "root", true),
        RecoveryVerdict::Failed {
            reason: "execution_blocked:unsupported".to_owned(),
            blocked: true,
        }
    );
    // No waiting Turn: a fresh dedicated attach keeps its normal classification.
    assert_eq!(
        classify_attach_recovery(true, None, "root", false),
        RecoveryVerdict::NoRootWork
    );
}
