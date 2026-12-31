//! `sessions.subagents` against a real Peri SQLite session store.
//!
//! The fixture writes a root tree through the real `SessionResources` facade
//! (`create_session` / `save_child` / `update_session_meta`), seeds the Swarm
//! row with its root identity, and then drives the real axum router over an
//! `AcpSwarmService`. No ACP host is spawned: these routes only read persisted
//! child-thread metadata and own history.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use peri_acp_types::messages::{BaseMessage, ContentBlock};
use peri_acp_types::session_resources::{
    ChildSnapshot, FrozenSnapshotBytes, FrozenState, NewSession, NewSessionMeta, SessionMetaPatch,
    SessionResources,
};
use peri_acp_types::store::{InheritedContext, PersistedPayload};
use peri_acp_types::thread::AgentStatus;
use peri_acp_types::workspace::{ResolvedWorkspace, SessionBinding};
use peri_resources::sessions::open_store_and_facade_for_tests;
use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{EnvironmentRef, SessionState};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{ProductionSwarmService, SwarmService};
use peri_swarm::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "test-deployment-key";

const LOGICAL: &str = "agent-subagents";
const OTHER_LOGICAL: &str = "agent-other";
const EMPTY_LOGICAL: &str = "agent-empty";

const ROOT: &str = "thread-root-a";
const DIRECT: &str = "thread-child-a";
const NESTED: &str = "thread-child-b";
const CLOSED: &str = "thread-child-c";

const OTHER_ROOT: &str = "thread-root-other";
const OTHER_CHILD: &str = "thread-child-other";

const EMPTY_ROOT: &str = "thread-root-empty";

const ROOT_AT: &str = "2026-01-01T00:00:00Z";
const DIRECT_AT: &str = "2026-01-01T00:00:01Z";
const NESTED_AT: &str = "2026-01-01T00:00:02Z";
const CLOSED_AT: &str = "2026-01-01T00:00:03Z";
const OTHER_AT: &str = "2026-01-01T00:00:04Z";

struct Fixture {
    router: Router,
    store: Arc<MemorySwarmStore>,
    closed_at: i64,
    _workspace: TempDir,
    _db: TempDir,
}

fn unix(rfc3339: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .expect("fixture timestamp")
        .timestamp()
}

fn git(root: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git fixture");
    assert!(
        output.status.success(),
        "Git fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn repository() -> TempDir {
    let directory = tempfile::tempdir().expect("repository");
    git(directory.path(), &["init", "-q"]);
    git(
        directory.path(),
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "base",
        ],
    );
    directory
}

fn root_session(id: &str, workspace: &ResolvedWorkspace, at: &str) -> NewSession {
    NewSession {
        thread_id: id.to_owned(),
        created_at: at.to_owned(),
        meta: NewSessionMeta {
            title: Some(format!("root {id}")),
            cwd: workspace.cwd.to_string_lossy().into_owned(),
            parent_thread_id: None,
            hidden: false,
            cancel_policy: Default::default(),
            snapshot_at_message_id: None,
        },
        binding: SessionBinding::from_workspace(workspace),
        frozen: FrozenSnapshotBytes::new(format!(r#"{{"v":1,"id":"{id}"}}"#)),
    }
}

async fn save_child(
    resources: &dyn SessionResources,
    root: &str,
    parent: &str,
    id: &str,
    title: Option<&str>,
    at: &str,
    workspace: &ResolvedWorkspace,
) {
    let root_frozen = match resources
        .load_session_snapshot(&root.to_owned())
        .await
        .expect("root snapshot")
        .frozen
    {
        FrozenState::Present(frozen) => frozen,
        other => panic!("root frozen must be present: {other:?}"),
    };
    let target = NewSession {
        thread_id: id.to_owned(),
        created_at: at.to_owned(),
        meta: NewSessionMeta {
            title: title.map(str::to_owned),
            cwd: workspace.cwd.to_string_lossy().into_owned(),
            parent_thread_id: Some(parent.to_owned()),
            // Every child is hidden from `sessions.list`; the official
            // subagent list must still include it.
            hidden: true,
            cancel_policy: Default::default(),
            snapshot_at_message_id: None,
        },
        binding: SessionBinding::from_workspace(workspace),
        frozen: root_frozen,
    };
    resources
        .save_child(&ChildSnapshot {
            target,
            parent_id: parent.to_owned(),
            root_id: root.to_owned(),
            inherited: InheritedContext {
                payloads: vec![PersistedPayload::Message(BaseMessage::human(
                    "private parent",
                ))],
                flags: HashMap::new(),
            },
        })
        .await
        .expect("save child");
}

async fn seed_session(
    store: &MemorySwarmStore,
    logical_id: &str,
    root_session_id: &str,
    cwd: &Path,
) {
    store
        .swarm_upsert_session(SwarmSessionRow {
            logical_id: logical_id.to_owned(),
            root_session_id: root_session_id.to_owned(),
            actor_key: format!("agent:{logical_id}"),
            cwd: cwd.to_string_lossy().into_owned(),
            state: SessionState::Idle,
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            agent_id: "root".to_owned(),
            agent: peri_swarm::domain::SessionAgentAttributes::default(),
            metadata: Default::default(),
            prompt_cache_options: None,
            environment: EnvironmentRef::none(),
            created_at: ROOT_AT.to_owned(),
            last_activity_at: ROOT_AT.to_owned(),
            last_item_seq: 0,
        })
        .await
        .expect("seed swarm session");
}

async fn fixture() -> Fixture {
    fixture_with_history(HistorySeed::Empty).await
}

enum HistorySeed {
    Empty,
    Conversation,
    Oversized,
}

async fn fixture_with_history(seed: HistorySeed) -> Fixture {
    let repo = repository();
    let workspace_root = tempfile::tempdir().expect("workspace root");
    let db = tempfile::tempdir().expect("session store");
    let db_path: PathBuf = db.path().join("threads.db");

    let (writer, facade) = open_store_and_facade_for_tests(&db_path)
        .await
        .expect("open session store");
    let workspace = facade
        .resolve_workspace(repo.path())
        .await
        .expect("resolve workspace");

    // Root A: direct child, nested grandchild (workflow-style), closed child.
    facade
        .create_session(&root_session(ROOT, &workspace, ROOT_AT))
        .await
        .expect("root A");
    save_child(
        &facade,
        ROOT,
        ROOT,
        DIRECT,
        Some("explorer"),
        DIRECT_AT,
        &workspace,
    )
    .await;
    save_child(
        &facade,
        ROOT,
        DIRECT,
        NESTED,
        Some("workflow: review the patch"),
        NESTED_AT,
        &workspace,
    )
    .await;
    save_child(
        &facade,
        ROOT,
        ROOT,
        CLOSED,
        Some("closed helper"),
        CLOSED_AT,
        &workspace,
    )
    .await;
    if matches!(seed, HistorySeed::Conversation) {
        let mut rows = vec![
            BaseMessage::human("<fork_directive>\nprivate rules</fork_directive>\n\nfirst"),
            BaseMessage::ai_from_blocks(vec![
                ContentBlock::text("checking"),
                ContentBlock::reasoning("private reasoning"),
                ContentBlock::tool_use("call", "example", json!({"private": "arguments"})),
            ]),
            BaseMessage::tool_result("call", "private tool result"),
        ];
        // At least one storage page is all non-displayable rows.
        rows.extend((0..200).map(|_| BaseMessage::system("private identity")));
        rows.extend([
            BaseMessage::ai("first reply"),
            BaseMessage::human("second<system-reminder>private reminder</system-reminder>"),
            BaseMessage::human(format!(
                "{}\nprivate summary",
                peri_acp_types::compact::CONTINUATION_HINT
            )),
            BaseMessage::human("[Harness hard memory: private runtime state]"),
            BaseMessage::ai("second reply"),
        ]);
        facade
            .append_history(
                &CLOSED.to_owned(),
                &rows
                    .into_iter()
                    .map(PersistedPayload::Message)
                    .collect::<Vec<_>>(),
            )
            .await
            .expect("closed history");
        facade
            .append_history(
                &NESTED.to_owned(),
                &[PersistedPayload::Message(BaseMessage::human("nested"))],
            )
            .await
            .expect("nested history");
    } else if matches!(seed, HistorySeed::Oversized) {
        facade
            .append_history(
                &DIRECT.to_owned(),
                &[
                    PersistedPayload::Message(BaseMessage::human("x".repeat(8 * 1024 * 1024))),
                    PersistedPayload::Message(BaseMessage::ai("latest")),
                ],
            )
            .await
            .expect("oversized history");
    }
    facade
        .update_session_meta(
            &CLOSED.to_owned(),
            &SessionMetaPatch {
                status: Some(AgentStatus::Done),
                ..SessionMetaPatch::default()
            },
        )
        .await
        .expect("close child");
    let closed_meta = facade
        .load_session_meta(&CLOSED.to_owned())
        .await
        .expect("closed meta");
    assert!(!closed_meta.agent_status.is_active());
    let closed_at = closed_meta.updated_at.timestamp();

    // Root B: one child that must not be visible from session A.
    facade
        .create_session(&root_session(OTHER_ROOT, &workspace, ROOT_AT))
        .await
        .expect("root B");
    save_child(
        &facade,
        OTHER_ROOT,
        OTHER_ROOT,
        OTHER_CHILD,
        Some("other session child"),
        OTHER_AT,
        &workspace,
    )
    .await;

    // Root C: no children, so a known session has an empty page.
    facade
        .create_session(&root_session(EMPTY_ROOT, &workspace, ROOT_AT))
        .await
        .expect("root C");

    // The first authorized request opens a fresh read-only pool. Wait for
    // the writer's WAL cleanup so that opening it cannot race a checkpoint.
    drop(facade);
    writer.close().await;

    let store = Arc::new(MemorySwarmStore::new());
    seed_session(&store, LOGICAL, ROOT, &workspace.cwd).await;
    seed_session(&store, OTHER_LOGICAL, OTHER_ROOT, &workspace.cwd).await;
    seed_session(&store, EMPTY_LOGICAL, EMPTY_ROOT, &workspace.cwd).await;

    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace_root.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config = SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config");
    let service = Arc::new(AcpSwarmService::new(
        store.clone(),
        ActorServiceConfig {
            session_store_path: Some(db_path),
            ..ActorServiceConfig::cluster_closed()
        },
    ));
    let served: Arc<dyn SwarmService> = Arc::new(ProductionSwarmService::with_commands(
        store.clone(),
        None,
        service,
    ));

    Fixture {
        router: build_router(AppState::new(served, Arc::new(config))),
        store,
        closed_at,
        _workspace: workspace_root,
        _db: db,
    }
}

fn request(method: Method, uri: &str, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder.body(Body::empty()).expect("request")
}

async fn get(router: &Router, uri: &str) -> (StatusCode, Value) {
    // A 100-row page exceeds the SQLite worker's command queue. A lost
    // handle handoff must fail this regression instead of hanging the suite.
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        router
            .clone()
            .oneshot(request(Method::GET, uri, Some(TOKEN))),
    )
    .await
    .expect("subagent read stalled")
    .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            panic!(
                "non-JSON response ({status}): {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    };
    (status, value)
}

fn ids(page: &Value) -> Vec<String> {
    page["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|item| item["id"].as_str().expect("id").to_owned())
        .collect()
}

#[tokio::test]
async fn subagents_list_projects_direct_nested_and_closed_children() {
    let fixture = fixture().await;
    let (status, page) = get(
        &fixture.router,
        &format!("/v1/agents/sessions/{LOGICAL}/subagents"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["object"], json!("list"));
    assert_eq!(page["has_more"], json!(false));
    assert_eq!(page["hasMore"], json!(false));
    assert!(page["nextCursor"].is_null(), "{page}");
    // Default desc, over (opened_at, id); the root itself is absent.
    assert_eq!(ids(&page), vec![CLOSED, NESTED, DIRECT]);
    assert!(!ids(&page).contains(&ROOT.to_owned()));

    let direct = &page["data"][2];
    assert_eq!(direct["id"], json!(DIRECT));
    assert_eq!(direct["object"], json!("agent.session.subagent"));
    assert_eq!(direct["session_id"], json!(LOGICAL));
    assert_eq!(direct["parent_agent_id"], json!("root"));
    assert_eq!(direct["name"], json!("explorer"));
    assert_eq!(direct["instructions"], Value::Null);
    assert_eq!(direct["opened_at"], json!(unix(DIRECT_AT)));
    assert!(direct["closed_at"].is_null());
    assert_eq!(direct["status"], json!("active"));

    let nested = &page["data"][1];
    assert_eq!(nested["id"], json!(NESTED));
    assert_eq!(nested["parent_agent_id"], json!(DIRECT));
    assert_eq!(nested["name"], json!("workflow: review the patch"));
    assert!(nested["closed_at"].is_null());
    assert_eq!(nested["status"], json!("active"));

    let closed = &page["data"][0];
    assert_eq!(closed["id"], json!(CLOSED));
    assert_eq!(closed["parent_agent_id"], json!("root"));
    assert_eq!(closed["status"], json!("closed"));
    assert_eq!(closed["opened_at"], json!(unix(CLOSED_AT)));
    assert_eq!(closed["closed_at"], json!(fixture.closed_at));
    assert!(fixture.closed_at >= unix(CLOSED_AT));

    // Ascending order reverses the same stable total order.
    let (status, ascending) = get(
        &fixture.router,
        &format!("/v1/agents/sessions/{LOGICAL}/subagents?order=asc"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ascending}");
    assert_eq!(ids(&ascending), vec![DIRECT, NESTED, CLOSED]);

    // Retrieve returns the same single object.
    let (status, single) = get(
        &fixture.router,
        &format!("/v1/agents/sessions/{LOGICAL}/subagents/{NESTED}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{single}");
    assert_eq!(single, nested.clone());

    // Hidden children are included; the root is not a subagent.
    let (status, root) = get(
        &fixture.router,
        &format!("/v1/agents/sessions/{LOGICAL}/subagents/{ROOT}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{root}");
    assert_eq!(root["error"]["code"], json!("unknown_agent"));
}

#[tokio::test]
async fn subagents_list_paginates_and_rejects_unknown_cursors() {
    let fixture = fixture().await;
    let base = format!("/v1/agents/sessions/{LOGICAL}/subagents");

    let (status, first) = get(&fixture.router, &format!("{base}?limit=2")).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(ids(&first), vec![CLOSED, NESTED]);
    assert_eq!(first["has_more"], json!(true));
    assert_eq!(first["nextCursor"], json!(NESTED));

    let (status, second) = get(&fixture.router, &format!("{base}?limit=2&after={NESTED}")).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(ids(&second), vec![DIRECT]);
    assert_eq!(second["has_more"], json!(false));
    assert!(second["nextCursor"].is_null(), "{second}");

    let (status, ascending) = get(
        &fixture.router,
        &format!("{base}?order=asc&limit=1&after={DIRECT}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ascending}");
    assert_eq!(ids(&ascending), vec![NESTED]);
    assert_eq!(ascending["has_more"], json!(true));
    assert_eq!(ascending["nextCursor"], json!(NESTED));

    let root_cursor = format!("after={ROOT}");
    for query in [
        "after=does-not-exist",
        root_cursor.as_str(),
        "limit=0",
        "limit=501",
        "order=sideways",
    ] {
        let (status, error) = get(&fixture.router, &format!("{base}?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {error}");
        assert_eq!(error["error"]["code"], json!("invalid_query"), "{query}");
        if query.starts_with("after=") || query.starts_with("limit=") {
            assert!(
                error["error"]["details"]["field"].is_string(),
                "{query}: {error}"
            );
        }
    }

    // A known session with no children is an empty page, not a 404.
    let (status, empty) = get(
        &fixture.router,
        &format!("/v1/agents/sessions/{EMPTY_LOGICAL}/subagents"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["data"], json!([]));
    assert_eq!(empty["has_more"], json!(false));
    assert!(empty["nextCursor"].is_null());
}

#[tokio::test]
async fn subagents_unknown_session_and_cross_session_are_404() {
    let fixture = fixture().await;

    let (status, error) = get(
        &fixture.router,
        "/v1/agents/sessions/no-such-agent/subagents",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));

    let (status, error) = get(
        &fixture.router,
        "/v1/agents/sessions/no-such-agent/subagents/thread-child-a",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));

    let (status, error) = get(
        &fixture.router,
        &format!("/v1/agents/sessions/{LOGICAL}/subagents/{OTHER_CHILD}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));

    let (status, error) = get(
        &fixture.router,
        &format!("/v1/agents/sessions/{OTHER_LOGICAL}/subagents/{DIRECT}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));

    let (status, error) = get(
        &fixture.router,
        &format!("/v1/agents/sessions/{EMPTY_LOGICAL}/subagents/{DIRECT}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));
}

#[tokio::test]
async fn subagent_history_requires_bearer_and_rejects_foreign_threads() {
    let fixture = fixture().await;
    let base = format!("/v1/agents/sessions/{LOGICAL}/subagents");

    for uri in [
        base.clone(),
        format!("{base}/{DIRECT}"),
        format!("{base}/{DIRECT}/items"),
        format!("{base}/{DIRECT}/turns"),
        format!("{base}/{DIRECT}/turns/turn_1"),
        format!("{base}/{DIRECT}/turns/turn_1/items"),
    ] {
        let response = fixture
            .router
            .clone()
            .oneshot(request(Method::GET, &uri, None))
            .await
            .expect("response");
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "the Bearer gate must run first: {uri}"
        );
    }

    for route in ["items", "turns", "turns/turn_1", "turns/turn_1/items"] {
        for child in [ROOT, OTHER_CHILD, "unknown"] {
            let uri = format!("{base}/{child}/{route}");
            let (status, error) = get(&fixture.router, &uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {error}");
            assert_eq!(error["error"]["code"], json!("unknown_agent"));
        }
    }
    for route in ["items", "turns"] {
        let uri = format!("{base}/{DIRECT}/{route}");
        let (status, page) = get(&fixture.router, &uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {page}");
        assert_eq!(page["data"], json!([]));
        assert_eq!(page["has_more"], false);
        assert!(page["first_id"].is_null());
        assert!(page["last_id"].is_null());
    }

    // The fixture's unrelated Swarm row stays untouched by read-only routes.
    let row = fixture
        .store
        .swarm_get_session(LOGICAL)
        .await
        .expect("store read")
        .expect("row");
    assert_eq!(row.root_session_id, ROOT);
}

#[tokio::test]
async fn subagent_history_is_own_public_text_with_stable_scoped_cursors() {
    let fixture = fixture_with_history(HistorySeed::Conversation).await;
    let router = &fixture.router;
    let base = format!("/v1/agents/sessions/{LOGICAL}/subagents");
    let child = format!("{base}/{CLOSED}");
    let (status, items) = get(router, &format!("{child}/items?order=asc")).await;
    assert_eq!(status, StatusCode::OK, "{items}");
    assert_eq!(items["object"], "list");
    assert!(items.get("items").is_none());
    assert!(!items.to_string().contains("private"), "{items}");
    let rows = items["data"].as_array().unwrap();
    let texts: Vec<_> = rows
        .iter()
        .map(|row| row["content"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        ["first", "checking", "first reply", "second", "second reply"]
    );
    assert_eq!(rows[0]["content"][0]["type"], "input_text");
    assert_eq!(rows[1]["phase"], "commentary");
    assert_eq!(rows[2]["phase"], "final_answer");
    assert_eq!(rows[4]["content"][0]["type"], "output_text");
    assert_eq!(items["first_id"], rows[0]["id"]);
    assert_eq!(items["last_id"], rows[4]["id"]);
    let before = rows[0]["turn_id"].as_str().unwrap();
    let after = rows[3]["turn_id"].as_str().unwrap();
    assert_ne!(before, after);
    let (status, latest) = get(router, &format!("{child}/turns?limit=1")).await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    assert_eq!(ids(&latest), [after]);
    assert_eq!(latest["has_more"], true);
    assert_eq!(latest["data"][0]["status"], "completed");
    assert_eq!(latest["data"][0]["completed_at"], fixture.closed_at);
    assert_eq!(latest["data"][0]["agent_id"], CLOSED);
    assert_eq!(latest["data"][0]["subagent_id"], CLOSED);
    assert_eq!(latest["data"][0]["session_id"], LOGICAL);
    assert!(latest["data"][0]["usage"].is_null());
    let (status, turn) = get(router, &format!("{child}/turns/{after}")).await;
    assert_eq!(status, StatusCode::OK, "{turn}");
    assert_eq!(turn, latest["data"][0]);
    let (status, earlier) = get(router, &format!("{child}/turns?after={after}&limit=1")).await;
    assert_eq!(status, StatusCode::OK, "{earlier}");
    assert_eq!(ids(&earlier), [before]);
    assert_eq!(earlier["has_more"], false);
    assert!(earlier["data"][0]["completed_at"].is_null());
    let turn_items = format!("{child}/turns/{before}/items");
    let (status, first) = get(router, &format!("{turn_items}?limit=2")).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["data"], json!([rows[2], rows[1]]));
    assert_eq!(first["has_more"], true);
    let cursor = first["last_id"].as_str().unwrap();
    let (status, second) = get(router, &format!("{turn_items}?after={cursor}")).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["data"], json!([rows[0]]));
    assert_eq!(second["has_more"], false);
    let (status, nested) = get(router, &format!("{base}/{NESTED}/turns")).await;
    assert_eq!(status, StatusCode::OK, "{nested}");
    assert_eq!(nested["data"][0]["status"], "in_progress");
    assert!(nested["data"][0]["completed_at"].is_null());
    for uri in [
        format!("{base}/{NESTED}/turns/{before}"),
        format!("{base}/{NESTED}/turns/{before}/items"),
    ] {
        let (status, error) = get(router, &uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {error}");
    }
    let wrong = rows[3]["id"].as_str().unwrap();
    for uri in [
        format!("{turn_items}?after={wrong}"),
        format!("{base}/{NESTED}/items?after={cursor}"),
        format!("{base}/{NESTED}/turns?after={after}"),
        format!("{child}/items?limit=101"),
        format!("{child}/turns?limit=0"),
        format!("{child}/items?limit=2&limit=3"),
        format!("{child}/turns?order=bad"),
    ] {
        let (status, error) = get(router, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["error"]["code"], "invalid_query");
    }
}

#[tokio::test]
async fn subagent_history_rejects_an_oversized_row_without_returning_a_partial_page() {
    let fixture = fixture_with_history(HistorySeed::Oversized).await;
    let url = format!("/v1/agents/sessions/{LOGICAL}/subagents/{DIRECT}/items?limit=1");
    let (status, error) = get(&fixture.router, &url).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error["error"]["code"], "items_scan_limit");
    assert!(error.get("data").is_none());
}
