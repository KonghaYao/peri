//! `upload_artifact` end-to-end over `openai_hosted` sessions: the body is
//! streamed from the sandbox bound to the session environment, never from the
//! host filesystem.

use std::path::Path;

use async_trait::async_trait;
use peri_swarm::domain::{
    ApprovalDecision, EnvironmentKind, EventCursor, InputOutcome, InputSubmission, ItemPage,
    ItemsWindow, OfficialSubagent, OfficialTurn, SessionView, SubagentPage, SubagentsWindow,
    SwarmError, TurnPage, TurnsWindow,
};
use peri_swarm::sandbox::{SandboxClient, SandboxClientConfig};
use peri_swarm::service::{
    ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EventSubscription,
    ProductionSwarmService, SessionCommands, SessionOverlay, SessionUpdateCommand,
};
use peri_swarm::store::{SwarmBindingRow, SwarmStore};
use tempfile::TempDir;
use url::Url;

use super::upload::{artifact_list, success_result};
use super::*;
use crate::sandbox_stub::SandboxStub;

const OUTER_TOKEN: &str = "outer-sandbox-token";
const ENVIRONMENT_ID: &str = "env-1";
const HOSTED_ID: &str = "hosted-a";

/// Session commands are never reached by `upload_artifact`; any call would be
/// a bug in the hosted file path.
struct HostedCommands;

fn unused() -> SwarmError {
    SwarmError::sandbox_bridge_unavailable("test_hosted_commands")
}

#[async_trait]
impl SessionCommands for HostedCommands {
    async fn create_session(
        &self,
        _command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        Err(unused())
    }

    async fn get_session(&self, _id: &LogicalId) -> Result<SessionView, SwarmError> {
        Err(unused())
    }

    async fn update_session(
        &self,
        _id: &LogicalId,
        _command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        Err(unused())
    }

    async fn delete_session(&self, _id: &LogicalId) -> Result<(), SwarmError> {
        Err(unused())
    }

    async fn list_turns(
        &self,
        _id: &LogicalId,
        _window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        Err(unused())
    }

    async fn get_turn(&self, _id: &LogicalId, _turn_id: &str) -> Result<OfficialTurn, SwarmError> {
        Err(unused())
    }

    async fn list_subagents(
        &self,
        _id: &LogicalId,
        _window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        Err(unused())
    }

    async fn get_subagent(
        &self,
        _id: &LogicalId,
        _subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        Err(unused())
    }

    async fn list_items(
        &self,
        _id: &LogicalId,
        _window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        Err(unused())
    }

    async fn accept_input(
        &self,
        _id: &LogicalId,
        _submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        Err(unused())
    }

    async fn respond_required_action(
        &self,
        _id: &LogicalId,
        _request_id: &str,
        _decision: ApprovalDecision,
        _input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        Err(unused())
    }

    async fn subscribe(
        &self,
        _id: &LogicalId,
        _start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        Err(unused())
    }

    async fn open_stream(&self, _id: &LogicalId) -> Result<EventSubscription, SwarmError> {
        Err(unused())
    }

    async fn live_overlay(&self, _id: &LogicalId) -> Result<Option<SessionOverlay>, SwarmError> {
        Err(unused())
    }

    async fn submit_input(
        &self,
        _id: &LogicalId,
        _submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        Err(unused())
    }
}

struct HostedHarness {
    h: Harness,
    stub: Arc<SandboxStub>,
    _sandbox_root: TempDir,
    host_cwd: TempDir,
}

fn harness_with_remote_service(max_file_bytes: u64, sandbox_url: &str) -> Harness {
    let sandbox_url = sandbox_url.to_owned();
    harness_with_service(max_file_bytes, move |store| {
        let client = SandboxClient::new(SandboxClientConfig {
            base_url: Url::parse(&sandbox_url).expect("sandbox URL"),
            token: Some(OUTER_TOKEN.to_owned()),
        });
        Arc::new(ProductionSwarmService::with_commands(
            Arc::clone(&store) as Arc<dyn SwarmStore>,
            Some(client),
            HostedCommands,
        ))
    })
}

async fn seed_hosted_session(h: &Harness, logical_id: &str, environment_id: &str, cwd: &str) {
    let environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some(environment_id.to_owned()),
    };
    h.store
        .swarm_upsert_session(session_row(logical_id, cwd, environment))
        .await
        .expect("seed hosted session");
}

async fn seed_binding(h: &Harness, logical_id: &str, environment_id: &str) {
    let sandbox_id = SandboxStub::sandbox_id_for(environment_id);
    let workspace = SandboxStub::workspace_path_for(&sandbox_id);
    let sandbox_root = workspace.parent().expect("sandbox root").to_path_buf();
    h.store
        .swarm_put_binding(SwarmBindingRow {
            logical_env_id: environment_id.to_owned(),
            logical_id: logical_id.to_owned(),
            sandbox_id,
            workspace_path: workspace.to_string_lossy().into_owned(),
            sandbox_root: sandbox_root.to_string_lossy().into_owned(),
            settings_profile: None,
            token_file: None,
            last_run_id: None,
            last_used_at: "2026-01-01T00:00:00Z".to_owned(),
        })
        .await
        .expect("seed binding");
}

async fn hosted_harness_with_max_bytes(max_file_bytes: u64) -> HostedHarness {
    let sandbox_root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(sandbox_root.path().to_path_buf()).await;
    let h = harness_with_remote_service(max_file_bytes, &sandbox_url);
    let host_cwd = tempfile::tempdir().expect("host cwd");
    seed_hosted_session(
        &h,
        HOSTED_ID,
        ENVIRONMENT_ID,
        &host_cwd.path().to_string_lossy(),
    )
    .await;
    seed_binding(&h, HOSTED_ID, ENVIRONMENT_ID).await;
    HostedHarness {
        h,
        stub,
        _sandbox_root: sandbox_root,
        host_cwd,
    }
}

async fn hosted_harness() -> HostedHarness {
    hosted_harness_with_max_bytes(1024 * 1024).await
}

fn write_file(root: &Path, relative: &str, content: &[u8]) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent dirs");
    }
    std::fs::write(path, content).expect("write file");
}

#[tokio::test]
async fn hosted_session_streams_the_sandbox_file_and_ignores_the_host_cwd() {
    let f = hosted_harness().await;
    let content = b"sandbox report bytes";
    // A decoy at the same relative path under the host cwd proves the hosted
    // branch never resolves host paths.
    write_file(f.host_cwd.path(), "sub/report.txt", b"host decoy");
    f.stub.seed_file(ENVIRONMENT_ID, "sub/report.txt", content);
    let token = token_for(&f.h, HOSTED_ID);

    let response = tool_call(&f.h, token.as_str(), json!({"path": "sub/report.txt"})).await;
    assert_no_leak(&response, &f.h, Some(token.as_str()));
    let artifact = success_result(&response);
    assert_eq!(artifact["object"], json!("agent.session.artifact"));
    assert_eq!(artifact["session_id"], json!(HOSTED_ID));
    assert_eq!(artifact["environment_id"], json!(ENVIRONMENT_ID));
    assert_eq!(artifact["turn_id"], json!(""));
    assert_eq!(artifact["path"], json!("report.txt"));
    assert_eq!(artifact["size_bytes"], json!(content.len()));
    assert_eq!(artifact["replayed"], json!(false));
    let id = artifact["id"].as_str().expect("artifact id");

    let (status, body) = rest_get(
        &f.h,
        &format!("/v1/agents/sessions/{HOSTED_ID}/artifacts/{id}/content"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, content, "artifact body must come from the sandbox");

    let reads = f.stub.file_reads.lock().clone();
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert_eq!(
        reads[0].sandbox_id,
        SandboxStub::sandbox_id_for(ENVIRONMENT_ID)
    );
    assert_eq!(reads[0].path, "sub/report.txt");
    assert_eq!(
        reads[0].authorization,
        Some(format!("Bearer {OUTER_TOKEN}")),
        "文件面沿用外层 Bearer"
    );
    assert_eq!(artifact_list(&f.h, HOSTED_ID).await.len(), 1);
}

#[tokio::test]
async fn hosted_paths_are_cleaned_before_reaching_the_sandbox() {
    let f = hosted_harness().await;
    f.stub.seed_file(ENVIRONMENT_ID, "inside.txt", b"inside");
    let token = token_for(&f.h, HOSTED_ID);
    let too_long = "a".repeat(4097);

    for path in [
        "",
        "/abs/file.txt",
        "../outside.txt",
        "dir/../inside.txt",
        "./inside.txt",
        "dir//file.txt",
        "dir\\file.txt",
        "dir/",
        "inside.txt\u{0}",
        "line\nbreak",
        too_long.as_str(),
    ] {
        let response = tool_call(&f.h, token.as_str(), json!({"path": path})).await;
        assert_tool_error(&response, "invalid_input");
        assert_no_leak(&response, &f.h, Some(token.as_str()));
    }
    assert!(
        f.stub.file_reads.lock().is_empty(),
        "hosted path cleaning must run before the sandbox call"
    );
    assert!(artifact_list(&f.h, HOSTED_ID).await.is_empty());
}

#[tokio::test]
async fn hosted_missing_file_and_lost_sandbox_map_to_distinct_errors() {
    let f = hosted_harness().await;
    f.stub.seed_file(ENVIRONMENT_ID, "present.txt", b"payload");
    let token = token_for(&f.h, HOSTED_ID);

    let missing = tool_call(&f.h, token.as_str(), json!({"path": "missing.txt"})).await;
    let body = assert_tool_error(&missing, "invalid_input");
    let message = body["result"]["structuredContent"]["error"]["message"]
        .as_str()
        .expect("message");
    assert!(message.contains("file not found"), "{message}");
    assert_no_leak(&missing, &f.h, Some(token.as_str()));
    assert!(artifact_list(&f.h, HOSTED_ID).await.is_empty());

    f.stub.lose(ENVIRONMENT_ID);
    let lost = tool_call(&f.h, token.as_str(), json!({"path": "present.txt"})).await;
    assert_tool_error(&lost, "unknown_environment");
    assert_no_leak(&lost, &f.h, Some(token.as_str()));
    assert!(artifact_list(&f.h, HOSTED_ID).await.is_empty());

    let reads = f.stub.file_reads.lock().clone();
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert_eq!(reads[0].path, "missing.txt");
    assert_eq!(reads[1].path, "present.txt");
}

#[tokio::test]
async fn hosted_download_failures_map_to_tool_errors() {
    let f = hosted_harness().await;
    f.stub.seed_file(ENVIRONMENT_ID, "present.txt", b"payload");
    let token = token_for(&f.h, HOSTED_ID);

    *f.stub.file_download_error.lock() = Some(StatusCode::PAYLOAD_TOO_LARGE);
    let oversized = tool_call(&f.h, token.as_str(), json!({"path": "present.txt"})).await;
    let body = assert_tool_error(&oversized, "request_too_large");
    let message = body["result"]["structuredContent"]["error"]["message"]
        .as_str()
        .expect("message");
    assert!(message.contains("size limit"), "{message}");
    assert_no_leak(&oversized, &f.h, Some(token.as_str()));

    *f.stub.file_download_error.lock() = Some(StatusCode::BAD_REQUEST);
    let rejected = tool_call(&f.h, token.as_str(), json!({"path": "present.txt"})).await;
    assert_tool_error(&rejected, "invalid_input");
    assert_no_leak(&rejected, &f.h, Some(token.as_str()));

    *f.stub.file_download_error.lock() = Some(StatusCode::SERVICE_UNAVAILABLE);
    let unavailable = tool_call(&f.h, token.as_str(), json!({"path": "present.txt"})).await;
    assert_tool_error(&unavailable, "sandbox_bridge_unavailable");
    assert_no_leak(&unavailable, &f.h, Some(token.as_str()));

    *f.stub.file_download_error.lock() = None;
    assert!(artifact_list(&f.h, HOSTED_ID).await.is_empty());
}

#[tokio::test]
async fn hosted_without_a_sandbox_client_maps_to_sandbox_bridge_unavailable() {
    let h = harness_with_service(1024 * 1024, |store| {
        Arc::new(ProductionSwarmService::with_commands(
            Arc::clone(&store) as Arc<dyn SwarmStore>,
            None,
            HostedCommands,
        ))
    });
    seed_hosted_session(&h, HOSTED_ID, ENVIRONMENT_ID, "/workspace").await;
    seed_binding(&h, HOSTED_ID, ENVIRONMENT_ID).await;
    let token = token_for(&h, HOSTED_ID);

    let response = tool_call(&h, token.as_str(), json!({"path": "a.txt"})).await;
    assert_tool_error(&response, "sandbox_bridge_unavailable");
    assert_no_leak(&response, &h, Some(token.as_str()));
    assert!(artifact_list(&h, HOSTED_ID).await.is_empty());
}

#[tokio::test]
async fn hosted_unknown_or_unbound_environment_fails_clearly() {
    let f = hosted_harness().await;

    let unbound_token = token_for(&f.h, "hosted-b");
    seed_hosted_session(&f.h, "hosted-b", "env-unbound", "/workspace").await;
    let unbound = tool_call(&f.h, unbound_token.as_str(), json!({"path": "a.txt"})).await;
    assert_tool_error(&unbound, "unknown_environment");
    assert_no_leak(&unbound, &f.h, Some(unbound_token.as_str()));

    let bare_token = token_for(&f.h, "hosted-c");
    let environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: None,
    };
    f.h.store
        .swarm_upsert_session(session_row("hosted-c", "/workspace", environment))
        .await
        .expect("seed bare hosted session");
    let bare = tool_call(&f.h, bare_token.as_str(), json!({"path": "a.txt"})).await;
    assert_tool_error(&bare, "invalid_input");
    assert_no_leak(&bare, &f.h, Some(bare_token.as_str()));

    assert!(artifact_list(&f.h, HOSTED_ID).await.is_empty());
}

#[tokio::test]
async fn hosted_stream_respects_the_artifact_size_cap() {
    let f = hosted_harness_with_max_bytes(4).await;
    f.stub.seed_file(ENVIRONMENT_ID, "big.bin", b"12345");
    f.stub.seed_file(ENVIRONMENT_ID, "ok.bin", b"1234");
    let token = token_for(&f.h, HOSTED_ID);

    let oversized = tool_call(&f.h, token.as_str(), json!({"path": "big.bin"})).await;
    let body = assert_tool_error(&oversized, "request_too_large");
    let message = body["result"]["structuredContent"]["error"]["message"]
        .as_str()
        .expect("message");
    assert!(message.contains('4'), "{message}");
    assert_no_leak(&oversized, &f.h, Some(token.as_str()));
    assert!(artifact_list(&f.h, HOSTED_ID).await.is_empty());

    let ok = success_result(&tool_call(&f.h, token.as_str(), json!({"path": "ok.bin"})).await);
    assert_eq!(ok["size_bytes"], json!(4));
    assert_eq!(ok["path"], json!("ok.bin"));
}

#[tokio::test]
async fn type_none_sessions_keep_reading_the_host_cwd_with_production_wiring() {
    let f = hosted_harness().await;
    let cwd = seed_none_session(&f.h, "agent-a").await;
    let content = b"host workspace file";
    write_file(&cwd, "report.txt", content);
    let token = token_for(&f.h, "agent-a");

    let response = tool_call(&f.h, token.as_str(), json!({"path": "report.txt"})).await;
    assert_no_leak(&response, &f.h, Some(token.as_str()));
    let artifact = success_result(&response);
    assert_eq!(artifact["environment_id"], json!(""));
    assert_eq!(artifact["path"], json!("report.txt"));
    assert_eq!(artifact["size_bytes"], json!(content.len()));

    let id = artifact["id"].as_str().expect("artifact id");
    let (status, body) = rest_get(
        &f.h,
        &format!("/v1/agents/sessions/agent-a/artifacts/{id}/content"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, content);
    assert!(
        f.stub.file_reads.lock().is_empty(),
        "type=none sessions must not touch the sandbox"
    );
}
