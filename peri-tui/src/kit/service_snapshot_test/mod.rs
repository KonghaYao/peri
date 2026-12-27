//! Tests for service_snapshot

use super::ACTIVE_EXECUTION_CWD;
use super::ACTIVE_SESSION_ID;
use super::AcpTuiClient;
use super::Arc;
use super::CancellationToken;
use super::Duration;
use super::Mutex;
use super::SlowSnapshotRefresh;
use super::SnapshotSource;
use super::THREAD_BROWSER_ARCHIVED;
use super::THREAD_BROWSER_SCOPE;
use super::THREAD_LIST_ERROR;
use super::THREAD_LIST_PAGE_COUNT;
use super::file_scan;
use super::memory_scan;

use crate::app::service_registry::ProcessResourceMonitor;

use chrono::Utc;
use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::IncomingMessage;
use peri_acp_types::permission::{PermissionMode, SharedPermissionMode};
use serde_json::{Value, json};
use serial_test::serial;
use std::time::Instant;

use super::{
    accept_cron_query_seq, claim_cron_query_seq, clear_cron_capability_denied, commit,
    derive_provider_and_model, mcp_revision, refresh_cron_projection, session_services, tick_once,
};

mod commit_gate;
mod cron_capability;
mod cron_refresh;
mod metadata;
mod projection;
mod scan;
mod startup;

fn reset_snapshot_atoms() {
    crate::kit::atoms::init_atoms();
    ACTIVE_EXECUTION_CWD.set(None);
    ACTIVE_SESSION_ID.set(String::new());
    THREAD_BROWSER_SCOPE.set(ThreadBrowserScope::Project);
    THREAD_BROWSER_ARCHIVED.set(false);
    THREAD_LIST_PAGE_COUNT.set(1);
    THREAD_LIST_ERROR.set(None);
    THREAD_LIST.state().write().clear();
    SERVICE_PROJECTION_ERROR.set(None);
    // 失败合并会参考已发布的 Cron 快照；隔离上一用例留下的列表与阶段。
    CRON_JOBS.state().write().clear();
    CRON_PROJECTION.set(crate::kit::atoms::CronProjection::default());
}

fn isolated_refresh() -> SlowSnapshotRefresh {
    SlowSnapshotRefresh {
        memory: memory_scan::MemoryScan {
            next: Instant::now() + Duration::from_secs(3600),
            entries: Vec::new(),
        },
        ..SlowSnapshotRefresh::default()
    }
}

fn workspace_json(cwd: &str) -> Value {
    json!({
        "project_id":"00000000-0000-0000-0000-000000000001",
        "workspace_id":"00000000-0000-0000-0000-000000000002",
        "cwd":cwd,"root":cwd,"relative_cwd":""
    })
}

fn entry_json(cwd: &str, title: &str) -> Value {
    json!({
        "thread": {"id":"00000000-0000-0000-0000-000000000003", "cwd":"/creation/path",
            "title":title,"message_count":3,"updated_at":"2026-09-12T00:00:00Z"},
        "binding": {"schema_version":1,"revision":1,
            "project_id":"00000000-0000-0000-0000-000000000001",
            "workspace_id":"00000000-0000-0000-0000-000000000002",
            "cwd_relative_to_workspace":""},
        "effective_cwd":cwd,"workspace_root":cwd
    })
}

async fn snapshot_client(cwd: &str) -> (AcpTuiClient, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("00000000-0000-0000-0000-000000000003", false);
    let cwd = cwd.to_string();
    let (queries, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(IncomingMessage::Request { id, method, params }) = server.recv().await {
            let result = match method.as_str() {
                "initialize" => {
                    json!({"protocolVersion": 2, "capabilities":{"_meta":{"peri.extensions":true, "peri.eventSchema":2, "peri.sessionWorkspaceV1":true}}})
                }
                "peri/session_context" => json!({"version":1,"workspace":workspace_json(&cwd),
                    "binding":entry_json(&cwd,"title")["binding"],"title":"Session title"}),
                "session/metadata" => {
                    json!({"title":"Session title","permissionMode":"accept_edit","modelAlias":"workspace-model"})
                }
                "plugin/list" => {
                    assert_eq!(params["sessionId"], "00000000-0000-0000-0000-000000000003");
                    json!({"plugins":[],"hooks":[{"event":"pretooluse","plugin_name":"target-hooks","command":"echo target","matcher":null}]})
                }
                "mcp/list" => {
                    assert_eq!(params["sessionId"], "00000000-0000-0000-0000-000000000003");
                    json!({"servers":[{"name":"target-mcp","transport":"stdio","connectionStatus":"connected","oauthStatus":"none","toolsCount":2}]})
                }
                "cron/list" => {
                    json!({"jobs":[{"id":"job-1","expression":"*/5 * * * *","prompt":"test prompt","enabled":true,"next_fire":null}]})
                }
                "session/list" => {
                    queries.send(params).expect(
                        "snapshot client: fixture channel must deliver its expected message",
                    );
                    json!({"sessions":[],"_meta":{"peri.sessionWorkspaceV1":{
                        "threads":[entry_json(&cwd,"Project thread")],"nextCursor":null}}})
                }
                other => panic!("unexpected request: {other}"),
            };
            server
                .send_response(id, Ok(result))
                .await
                .expect("snapshot client: fixture task and request must complete successfully");
        }
    });
    client
        .register_ui_commands(&[])
        .await
        .expect("snapshot client: fixture task and request must complete successfully");
    (client, rx)
}

fn make_minimal_source(client: Option<AcpTuiClient>) -> SnapshotSource {
    let peri_config = Arc::new(parking_lot::RwLock::new(
        crate::config::PeriConfig::default(),
    ));
    let permission_mode = SharedPermissionMode::new(PermissionMode::Default);
    let monitor = Arc::new(Mutex::new(ProcessResourceMonitor::new()));

    SnapshotSource {
        cwd: ".".into(),
        client,
        peri_config,
        permission_mode,
        resource_monitor: monitor,
        hooks: Vec::new(),
        plugins: Vec::new(),
        providers: Vec::new(),
    }
}

/// `cron/list` 的逐轮响应：同一 fixture 会话里模拟成功→失败、首读失败等序列。
enum CronReply {
    Ok(Value),
    /// 一般读取失败（`-32603`）：暂时失败，保留只读值或报 Failed。
    Failed,
    /// 会话没有装配 Cron 能力（`-32601`）：不可用，不是读取失败。
    Unsupported,
    /// 在请求处理期间模拟一次按需重读 bump：周期批在 bump 前开始、bump 后失败返回。
    FailedAfterRereadBump,
    /// 在请求处理期间模拟「更新的按需重读刚记录 `-32601`」：本批成功返回空列表，
    /// 但发布纪元已经落后于那条拒绝。
    OkAfterNewerDenial,
}

/// 只服务周期采样所需请求的客户端；`cron/list` 按轮次取 `replies`。
///
/// 返回的计数器统计实际发出的 `cron/list` 请求数——能力关闭后必须停止重发。
async fn snapshot_client_with_cron(
    cwd: &str,
    replies: Vec<CronReply>,
) -> (AcpTuiClient, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("00000000-0000-0000-0000-000000000003", false);
    let cwd = cwd.to_string();
    let cron_requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = cron_requests.clone();
    tokio::spawn(async move {
        let mut round = 0usize;
        while let Some(IncomingMessage::Request { id, method, params }) = server.recv().await {
            let result = match method.as_str() {
                "initialize" => {
                    json!({"protocolVersion": 2, "capabilities":{"_meta":{"peri.extensions":true, "peri.eventSchema":2, "peri.sessionWorkspaceV1":true}}})
                }
                "peri/session_context" => json!({"version":1,"workspace":workspace_json(&cwd),
                    "binding":entry_json(&cwd,"title")["binding"],"title":"Session title"}),
                "session/metadata" => {
                    json!({"title":"Session title","permissionMode":"accept_edit","modelAlias":"workspace-model"})
                }
                "plugin/list" => {
                    json!({"plugins":[],"hooks":[{"event":"pretooluse","plugin_name":"target-hooks","command":"echo target","matcher":null}]})
                }
                "mcp/list" => {
                    json!({"servers":[{"name":"target-mcp","transport":"stdio","connectionStatus":"connected","oauthStatus":"none","toolsCount":2}]})
                }
                "cron/list" => {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let index = round.min(replies.len().saturating_sub(1));
                    round += 1;
                    match &replies[index] {
                        CronReply::Ok(value) => value.clone(),
                        CronReply::OkAfterNewerDenial => {
                            // 更新的重读在本批查询之后发起：领取更大的起始序号，
                            // 其能力否定随同一次被接受的发布写入。
                            let newer = super::claim_cron_query_seq();
                            super::session_services::mark_cron_capability_denied(
                                &("newer-reread".to_string(), 0),
                                0,
                                newer,
                            );
                            super::accept_cron_query_seq(newer);
                            json!({"jobs":[]})
                        }
                        reply @ (CronReply::Failed
                        | CronReply::Unsupported
                        | CronReply::FailedAfterRereadBump) => {
                            if matches!(reply, CronReply::FailedAfterRereadBump) {
                                // 期间有更晚发起的查询通过发布门：本批返回时已过期。
                                let newer = super::claim_cron_query_seq();
                                super::accept_cron_query_seq(newer);
                            }
                            let (code, message) = match reply {
                                CronReply::Failed | CronReply::FailedAfterRereadBump => {
                                    (-32603, "cron read failed")
                                }
                                _ => (-32601, "session cron capability unsupported"),
                            };
                            server
                                .send_response(
                                    id,
                                    Err(peri_acp::transport::types::AcpError::new(code, message)),
                                )
                                .await
                                .expect(
                                    "cron fixture: fixture task and request must complete successfully",
                                );
                            continue;
                        }
                    }
                }
                "session/list" => {
                    json!({"sessions":[],"_meta":{"peri.sessionWorkspaceV1":{
                        "threads":[entry_json(&cwd,"Project thread")],"nextCursor":null}}})
                }
                other => panic!("unexpected request: {other}"),
            };
            server
                .send_response(id, Ok(result))
                .await
                .expect("cron fixture: fixture task and request must complete successfully");
            let _ = params;
        }
    });
    client
        .register_ui_commands(&[])
        .await
        .expect("cron fixture: fixture task and request must complete successfully");
    (client, cron_requests)
}

use crate::kit::atoms::McpInitPhase;

use crate::kit::atoms::CRON_JOBS;

use crate::kit::atoms::CRON_PROJECTION;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::MCP_PROJECTION_ERROR;

use crate::kit::atoms::PLUGIN_PROJECTION_ERROR;

use crate::kit::atoms::CURRENT_SESSION_TITLE;

use crate::kit::atoms::FILE_LIST;

use crate::kit::atoms::HOOK_LIST;

use crate::kit::atoms::HookSummary;

use crate::kit::atoms::MCP_SERVERS;

use crate::kit::atoms::PLUGIN_LIST;

use crate::kit::atoms::SERVICE_PROJECTION_ERROR;

use crate::kit::atoms::SERVICE_SNAPSHOT;

use crate::kit::atoms::ServiceSnapshot;

use crate::kit::atoms::THREAD_LIST;

use crate::kit::atoms::ThreadBrowserScope;

use crate::kit::atoms::ThreadSummary;
