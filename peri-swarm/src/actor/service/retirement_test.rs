//! P4 共享退役规则：阻断矩阵、停止证明与 Vault 路由。
//!
//! 这里只装配一个真实的 [`AcpSwarmService`] + `ItemLog`，ACP 子宿主用内存
//! transport 代替。停止证明由 `AcpChild::for_test*` 的缓存报告控制：普通 child
//! 关闭未确认，`for_test_complete` 已确认。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use peri_acp::transport::mpsc::{mpsc_transport_pair, MpscServerTransport};
use peri_acp::transport::types::AcpError;
use peri_acp::transport::AcpTransport as _;
use serde_json::{json, Value};

use super::retirement::{
    first_incomplete_report, RetirementBlockers, RetirementOutcome, RetirementReason,
};
use super::*;
use crate::actor::reader::ItemLog;
use crate::actor::runtime::AcpChild;
use crate::domain::{
    EnvironmentRef, ErrorCode, InputKind, InputMode, InputSubmission, LogicalId, McpToolSpec,
    SessionState,
};
use crate::observability::{LifecycleCounters, StopReason};
use crate::service::SessionCommands;
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

const LOGICAL_ID: &str = "agent-retirement-test";

fn logical_id() -> LogicalId {
    LogicalId::parse(LOGICAL_ID).expect("logical id")
}

fn tool() -> McpToolSpec {
    let mut spec = McpToolSpec::new("server-a", "https://mcp.example.test/mcp");
    spec.require_approval = Some(json!("always"));
    spec
}

fn permission() -> Value {
    json!({
        "_meta": { "peri.mcp": { "server": "server-a", "tool": "search" } },
        "subject": {"type":"tool_call", "toolCall": {
            "toolCallId": "call-1",
            "title": "search",
            "rawInput": { "query": "x" },
        }},
    })
}

fn session_row(tools: Vec<McpToolSpec>) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: LOGICAL_ID.to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-0000000000f1".to_owned(),
        actor_key: format!("agent/{LOGICAL_ID}"),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: tools,
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        environment: EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-11-24T00:00:00Z".to_owned(),
        last_activity_at: "2026-11-24T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

fn turn_submission(input_id: &str) -> InputSubmission {
    InputSubmission {
        input_id: input_id.to_owned(),
        kind: InputKind::User,
        mode: InputMode::Turn,
        text: Some("hello".to_owned()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

struct Fixture {
    service: Arc<AcpSwarmService>,
    runtime: Arc<SessionRuntime>,
    log: Arc<ItemLog>,
    handoff: Option<Arc<ManualHandoff>>,
    /// The fake host side; `session/bg-tasks` probes land here.
    server: Arc<MpscServerTransport>,
}

async fn fixture(
    complete_stop: bool,
    vault: bool,
    manual: bool,
    tools: Vec<McpToolSpec>,
) -> Fixture {
    fixture_with_config(
        complete_stop,
        vault,
        manual,
        tools,
        ActorServiceConfig::cluster_closed(),
    )
    .await
}

async fn fixture_with_config(
    complete_stop: bool,
    vault: bool,
    manual: bool,
    tools: Vec<McpToolSpec>,
    config: ActorServiceConfig,
) -> Fixture {
    let store = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row(tools.clone()))
        .await
        .expect("session row");
    let mut service = AcpSwarmService::new(store.clone(), config);
    let handoff = manual.then(|| Arc::new(ManualHandoff::new()));
    if let Some(handoff) = &handoff {
        service = service.with_manual_handoff(Arc::clone(handoff));
    }
    let service = Arc::new(service);
    let hub = service.hub_for(LOGICAL_ID);
    let log = Arc::new(
        ItemLog::new(LOGICAL_ID, store, hub.sender(), hub.tail())
            .with_approval_declarations(&tools),
    );
    let (client, server) = mpsc_transport_pair();
    let child = if complete_stop {
        AcpChild::for_test_complete(Arc::new(client), "sess-retirement")
    } else {
        AcpChild::for_test_unconfirmed(Arc::new(client), "sess-retirement")
    };
    let mut runtime = SessionRuntime::new(Arc::new(child), Arc::clone(&log));
    if vault {
        runtime.mark_vault_for_test();
    }
    let runtime = Arc::new(runtime);
    service.publish_runtime(Arc::clone(&runtime));
    Fixture {
        service,
        runtime,
        log,
        handoff,
        server: Arc::new(server),
    }
}

/// The fake host's background-task state; the count is host-owned, not the
/// runtime's prompt-reply snapshot.
#[derive(Clone, Default)]
struct HostBackground {
    pending: Arc<AtomicU32>,
}

impl HostBackground {
    fn set(&self, pending: u32) {
        self.pending.store(pending, Ordering::SeqCst);
    }
}

/// Answer `session/bg-tasks` from [`HostBackground`] until the client closes.
fn answer_background_probes(
    server: Arc<MpscServerTransport>,
) -> (HostBackground, tokio::task::JoinHandle<()>) {
    let host = HostBackground::default();
    let pending = Arc::clone(&host.pending);
    let responder = tokio::spawn(async move {
        while let Some(message) = server.recv().await {
            let peri_acp::transport::types::IncomingMessage::Request { id, method, .. } = message
            else {
                continue;
            };
            let result = if method == "session/bg-tasks" {
                let tasks: Vec<Value> = (0..pending.load(Ordering::SeqCst))
                    .map(|index| json!({ "task_id": format!("bg-{index}"), "status": "running" }))
                    .collect();
                Ok(json!({ "source": "live", "tasks": tasks }))
            } else {
                Err(AcpError::new(-32601, format!("unexpected {method}")))
            };
            let _ = server.send_response(id, result).await;
        }
    });
    (host, responder)
}

async fn idle(service: &AcpSwarmService) -> RetirementOutcome {
    service
        .close_generation(&logical_id(), RetirementReason::Idle, Duration::ZERO)
        .await
        .expect("idle blockers")
}

#[tokio::test]
async fn mini_rechecks_cron_even_when_pending_tasks_is_zero() {
    use crate::actor::DeploymentCapabilityProfile;
    let fixture = fixture_with_config(
        true,
        false,
        false,
        Vec::new(),
        ActorServiceConfig::new(DeploymentCapabilityProfile::MiniFull),
    )
    .await;
    let server = Arc::clone(&fixture.server);
    let host = tokio::spawn(async move {
        for answer in [
            Ok(json!({ "active": true })),
            Err(AcpError::new(-32603, "resource unavailable")),
            Ok(json!({ "active": true })),
            Err(AcpError::new(-32603, "resource unavailable")),
            Ok(json!({})),
            Ok(json!({ "active": false })),
        ] {
            let Some(peri_acp::transport::types::IncomingMessage::Request { id, method, params }) =
                server.recv().await
            else {
                panic!("expected a cron activity request")
            };
            assert_eq!(method, "_peri/cron_activity");
            assert_eq!(params, json!({ "sessionId": "sess-retirement" }));
            server.send_response(id, answer).await.unwrap();
        }
    });

    let mut runtime =
        SessionRuntime::new(Arc::clone(&fixture.runtime.child), Arc::clone(&fixture.log));
    runtime.artifact_expires_at = Some(1);
    let runtime = Arc::new(runtime);
    fixture.service.publish_runtime(Arc::clone(&runtime));
    // Renewal cannot replace a host with active or unconfirmed cron.
    for _ in 0..2 {
        assert!(fixture.service.ensure_live(&logical_id()).await.unwrap());
        assert!(Arc::ptr_eq(
            &runtime,
            &fixture.service.slot_for(&logical_id()).unwrap()
        ));
    }
    assert_eq!(runtime.pending_background(), 0);
    let blockers = expect_blocked(idle(&fixture.service).await);
    assert!(blockers.active_cron);
    assert_eq!(blockers.describe()["activeCron"], true);
    for _ in 0..2 {
        let blockers = expect_blocked(idle(&fixture.service).await);
        assert!(blockers.cron_unconfirmed);
        assert!(fixture.service.is_live(&logical_id()));
    }
    assert!(matches!(
        idle(&fixture.service).await,
        RetirementOutcome::Retired { .. }
    ));
    host.await.unwrap();
    assert!(!fixture.service.is_live(&logical_id()));
}

#[tokio::test]
async fn cluster_idle_and_explicit_mini_close_need_no_cron_answer() {
    use crate::actor::DeploymentCapabilityProfile::{ClusterClosed, MiniFull};
    for (profile, reason) in [
        (ClusterClosed, RetirementReason::Idle),
        (MiniFull, RetirementReason::Delete),
        (MiniFull, RetirementReason::ProcessExit),
    ] {
        let fixture = fixture_with_config(
            true,
            false,
            false,
            Vec::new(),
            ActorServiceConfig::new(profile),
        )
        .await;
        let outcome = fixture
            .service
            .close_generation(&logical_id(), reason, Duration::from_secs(1))
            .await
            .unwrap();
        assert!(
            matches!(outcome, RetirementOutcome::Retired { .. }),
            "{profile:?} {reason:?}"
        );
    }
}

fn expect_blocked(outcome: RetirementOutcome) -> RetirementBlockers {
    match outcome {
        RetirementOutcome::Blocked(blockers) => blockers,
        other => panic!("expected a blocked retirement, got {other:?}"),
    }
}

#[tokio::test]
async fn an_open_turn_blocks_idle_retirement() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    fixture
        .log
        .begin_turn("req-open", "turn-open")
        .await
        .expect("turn opens");

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert!(blockers.open_turn);
    assert!(!blockers.running_turn, "the slot is not published");
    assert!(fixture.log.has_open_turn(), "idle must not settle the turn");
    assert!(fixture.service.is_live(&logical_id()));
}

#[tokio::test]
async fn a_queued_turn_blocks_idle_retirement() {
    let fixture = fixture(false, false, true, Vec::new()).await;
    fixture
        .service
        .accept_input(&logical_id(), turn_submission("input-queued"))
        .await
        .expect("input accepted");
    assert_eq!(
        fixture.handoff.as_ref().expect("manual handoff").pending(),
        1,
        "the turn is accepted but not started"
    );
    assert!(fixture.log.has_open_turn());

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert!(blockers.open_turn);
    assert!(fixture.service.is_live(&logical_id()));
}

#[tokio::test]
async fn a_pending_approval_blocks_idle_retirement() {
    let fixture = fixture(false, false, false, vec![tool()]).await;
    fixture
        .log
        .begin_turn("req-approval", "turn-approval")
        .await
        .expect("turn opens");
    fixture
        .log
        .begin_permission(&json!(1), &permission())
        .await
        .expect("pending approval");
    assert_eq!(fixture.log.required_actions().len(), 1);

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert_eq!(blockers.pending_approvals, 1);
    assert!(blockers.open_turn);
    assert!(fixture.service.is_live(&logical_id()));
}

#[tokio::test]
async fn a_subscription_blocks_idle_retirement_until_it_ends() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    let stream = fixture
        .service
        .open_stream(&logical_id())
        .await
        .expect("pre-subscribe");

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert_eq!(blockers.subscriptions, 1);
    assert!(blockers.activity >= 1, "the stream owns an activity proof");

    drop(stream);
    let blockers = fixture
        .service
        .retirement_blockers(&logical_id(), true)
        .await
        .expect("blockers");
    assert_eq!(blockers.subscriptions, 0);
    assert_eq!(blockers.activity, 0);
}

#[tokio::test]
async fn an_inflight_commit_blocks_idle_retirement() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    fixture
        .service
        .inflight_commits
        .lock()
        .insert("commit-1".to_owned());

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert_eq!(blockers.inflight_commits, 1);

    fixture.service.inflight_commits.lock().clear();
    let blockers = fixture
        .service
        .retirement_blockers(&logical_id(), true)
        .await
        .expect("blockers");
    assert_eq!(blockers.inflight_commits, 0);
}

#[tokio::test]
async fn a_managed_task_blocks_idle_retirement() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    let task = fixture.service.tasks.spawn(std::future::pending::<()>());

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert_eq!(blockers.tasks, 1);

    task.abort();
    let _ = task.await;
}

/// The prompt-reply snapshot blocks retirement, but it is not a lease: once the
/// host reports no unsettled task, the same generation retires without a new
/// input and without clearing the stored snapshot by hand.
#[tokio::test]
async fn a_background_task_that_finished_unblocks_idle_retirement() {
    let fixture = fixture(true, false, false, Vec::new()).await;
    let (host, responder) = answer_background_probes(Arc::clone(&fixture.server));
    host.set(1);
    fixture.runtime.set_pending_background(1);

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert_eq!(blockers.pending_background, 1);
    assert!(fixture.service.is_live(&logical_id()));

    // The task finishes in the host; nothing writes the runtime snapshot.
    host.set(0);
    match idle(&fixture.service).await {
        RetirementOutcome::Retired { reports } => {
            assert_eq!(reports.len(), 1);
            assert!(reports[0].complete);
        }
        other => panic!("expected a retired generation, got {other:?}"),
    }
    assert_eq!(
        fixture.runtime.pending_background(),
        0,
        "the host probe replaced the snapshot"
    );
    assert!(!fixture.service.is_live(&logical_id()));

    responder.abort();
    let _ = responder.await;
}

/// A probe that started before a new turn must not overwrite the newer
/// snapshot: the host can answer `0` after the turn already reported `1`.
#[tokio::test]
async fn a_stale_background_probe_does_not_overwrite_a_newer_turn_snapshot() {
    use tokio::sync::oneshot;

    let fixture = fixture(true, false, false, Vec::new()).await;
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let server = Arc::clone(&fixture.server);
    let responder = tokio::spawn(async move {
        let Some(peri_acp::transport::types::IncomingMessage::Request { id, method, .. }) =
            server.recv().await
        else {
            return;
        };
        assert_eq!(method, "session/bg-tasks");
        let _ = started_tx.send(());
        let _ = release_rx.await;
        let _ = server
            .send_response(id, Ok(json!({ "source": "live", "tasks": [] })))
            .await;
    });

    fixture.runtime.set_pending_background(1);
    let probe_runtime = Arc::clone(&fixture.runtime);
    let probe = tokio::spawn(async move { probe_runtime.refresh_pending_background().await });
    started_rx.await.expect("the probe reaches the host");

    // 新 turn 开始（清 0）后 prompt 又报告一条后台任务：1 → 0 → 1。
    fixture.runtime.set_pending_background(0);
    fixture.runtime.set_pending_background(1);

    release_tx.send(()).expect("the probe is released");
    let observed = probe.await.expect("probe join").expect("probe result");
    assert_eq!(observed, 1, "the stale probe reports the newer snapshot");
    assert_eq!(
        fixture.runtime.pending_background(),
        1,
        "a stale zero must not overwrite the newer turn snapshot"
    );
    responder.await.expect("responder join");
}

#[tokio::test]
async fn a_confirmed_stop_retires_the_generation() {
    let fixture = fixture(true, false, false, Vec::new()).await;
    match idle(&fixture.service).await {
        RetirementOutcome::Retired { reports } => {
            assert_eq!(reports.len(), 1);
            assert!(reports[0].complete);
            assert_eq!(reports[0].report, "complete");
        }
        other => panic!("expected a retired generation, got {other:?}"),
    }
    assert!(!fixture.service.is_live(&logical_id()));
    assert_eq!(fixture.service.activity().total(), 0);
}

#[tokio::test]
async fn an_unconfirmed_delete_keeps_the_generation() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    let outcome = fixture
        .service
        .close_generation(&logical_id(), RetirementReason::Delete, Duration::ZERO)
        .await
        .expect("delete blockers");
    match outcome {
        RetirementOutcome::StopUnconfirmed { reports, .. } => {
            assert_eq!(reports.len(), 1);
            assert!(!reports[0].complete);
        }
        other => panic!("expected an unconfirmed stop, got {other:?}"),
    }
    // The executor no longer serves the failed generation; the directory keeps
    // the entry blocked (covered by the keyed-directory test).
    assert!(!fixture.service.is_live(&logical_id()));
}

/// The dedicated Vault host never degrades to an ordinary shutdown. A stale
/// `Delete` must report `StopUnconfirmed` even though the child would have
/// confirmed an ordinary stop.
#[tokio::test]
async fn a_vault_generation_is_never_closed_by_the_ordinary_path() {
    let fixture = fixture(true, true, false, Vec::new()).await;

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert!(blockers.vault_live, "idle retirement leaves Vault running");

    let outcome = fixture
        .service
        .close_generation(&logical_id(), RetirementReason::Delete, Duration::ZERO)
        .await
        .expect("delete blockers");
    match outcome {
        RetirementOutcome::StopUnconfirmed { reports, blockers } => {
            assert!(reports.is_empty(), "the ordinary child was not stopped");
            assert!(blockers.vault_live);
        }
        other => panic!("expected the Vault routing to refuse, got {other:?}"),
    }
    assert!(fixture.service.is_live(&logical_id()));
}

/// The engine sleep callback must not report an unconfirmed stop as success.
#[tokio::test]
async fn an_unconfirmed_engine_sleep_stop_is_an_error() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    let error = fixture
        .service
        .retire_for_engine_sleep()
        .await
        .expect_err("an unconfirmed stop must not report a clean sleep");
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(
        error.details()["operation"],
        json!("local_stop_unconfirmed")
    );
    assert!(!fixture.service.is_live(&logical_id()));
}

#[tokio::test]
async fn a_confirmed_engine_sleep_stop_closes_the_host() {
    let fixture = fixture(true, false, false, Vec::new()).await;
    fixture
        .service
        .retire_for_engine_sleep()
        .await
        .expect("confirmed stop");
    assert!(!fixture.service.is_live(&logical_id()));
}

/// The idle rule leaves a Vault host to its dedicated proof, but the engine is
/// already suspending the actor: the callback closes it as a lost host.
#[tokio::test]
async fn a_vault_engine_sleep_falls_back_to_host_loss() {
    let fixture = fixture(true, true, false, Vec::new()).await;
    fixture
        .service
        .retire_for_engine_sleep()
        .await
        .expect("the forced close confirms the stop");
    assert!(!fixture.service.is_live(&logical_id()));
}

#[tokio::test]
async fn an_unconfirmed_engine_destroy_keeps_the_unconfirmed_outcome() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    match fixture.service.retire_for_engine_destroy().await {
        RetirementOutcome::StopUnconfirmed { reports, .. } => {
            assert_eq!(first_incomplete_report(&reports), Some("incomplete"));
        }
        other => panic!("destroy must keep the unconfirmed outcome, got {other:?}"),
    }
    assert!(!fixture.service.is_live(&logical_id()));
}

/// A counted executor assembled like Cluster's per-activation factory.
async fn counted_fixture(complete_stop: bool, counters: &LifecycleCounters) -> Fixture {
    let store = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row(Vec::new()))
        .await
        .expect("session row");
    let factory = SessionFactory::per_activation_counted(
        store.clone(),
        ActorServiceConfig::cluster_closed(),
        None,
        counters.clone(),
    );
    let service = Arc::new(factory.executor(logical_id()));
    let hub = service.hub_for(LOGICAL_ID);
    let log = Arc::new(ItemLog::new(LOGICAL_ID, store, hub.sender(), hub.tail()));
    let (client, server) = mpsc_transport_pair();
    let child = if complete_stop {
        AcpChild::for_test_complete(Arc::new(client), "sess-retirement")
    } else {
        AcpChild::for_test_unconfirmed(Arc::new(client), "sess-retirement")
    };
    let runtime = Arc::new(SessionRuntime::new(Arc::new(child), Arc::clone(&log)));
    service.publish_runtime(Arc::clone(&runtime));
    Fixture {
        service,
        runtime,
        log,
        handoff: None,
        server: Arc::new(server),
    }
}

#[tokio::test]
async fn a_confirmed_idle_stop_is_counted_by_reason_and_outcome() {
    let counters = LifecycleCounters::new();
    let fixture = counted_fixture(true, &counters).await;
    assert_eq!(counters.snapshot().live_hosts, 1, "publish adds one host");

    let outcome = idle(&fixture.service).await;
    assert!(matches!(outcome, RetirementOutcome::Retired { .. }));
    let snapshot = counters.snapshot();
    assert_eq!(snapshot.live_hosts, 0);
    assert_eq!(snapshot.stops_total(), 1);
    assert_eq!(snapshot.stop_unconfirmed_total(), 0);
    assert_eq!(snapshot.idle_retired_total(), 1);
    let idle = snapshot.stops_by_reason[StopReason::Idle.index()];
    assert_eq!((idle.confirmed, idle.unconfirmed), (1, 0));
}

#[tokio::test]
async fn an_unconfirmed_idle_stop_is_counted_without_claiming_a_retire() {
    let counters = LifecycleCounters::new();
    let fixture = counted_fixture(false, &counters).await;

    let outcome = idle(&fixture.service).await;
    assert!(matches!(outcome, RetirementOutcome::StopUnconfirmed { .. }));
    let snapshot = counters.snapshot();
    assert_eq!(snapshot.live_hosts, 0);
    assert_eq!(snapshot.stops_total(), 1);
    assert_eq!(snapshot.stop_unconfirmed_total(), 1);
    assert_eq!(snapshot.idle_retired_total(), 0);
    let idle = snapshot.stops_by_reason[StopReason::Idle.index()];
    assert_eq!((idle.confirmed, idle.unconfirmed), (0, 1));
}

#[tokio::test]
async fn a_process_exit_stop_is_counted_by_its_reason() {
    let counters = LifecycleCounters::new();
    let fixture = counted_fixture(true, &counters).await;

    let outcome = fixture
        .service
        .close_generation(&logical_id(), RetirementReason::ProcessExit, Duration::ZERO)
        .await
        .expect("process exit stop");
    assert!(matches!(outcome, RetirementOutcome::Retired { .. }));
    let snapshot = counters.snapshot();
    assert_eq!(snapshot.live_hosts, 0);
    assert_eq!(
        snapshot.stops_by_reason[StopReason::ProcessExit.index()].confirmed,
        1
    );
    assert_eq!(
        snapshot.stops_by_reason[StopReason::Delete.index()].confirmed,
        0
    );
}

#[tokio::test]
async fn a_replacement_must_not_lose_its_unconfirmed_child() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    let id = logical_id();
    let service = &fixture.service;
    let report = service.shutdown_for_replacement(&id).await.unwrap();
    assert!(!report.complete);
    assert!(!service.is_live(&id));
    for _ in 0..2 {
        let err = service.ensure_live(&id).await.unwrap_err();
        assert_eq!(err.details()["reason"], "stop_unconfirmed");
        assert!(service.stopping.lock().is_some());
        assert!(!service.is_live(&id));
    }
    assert_eq!(service.shutdown_all().await, vec![report]);
}

#[tokio::test]
async fn opener_retry_uses_the_receipt_before_rejecting_a_busy_turn() {
    let fixture = fixture(true, false, true, Vec::new()).await;
    let id = logical_id();
    for _ in 0..3 {
        fixture
            .service
            .accept_initial_input(&fixture.runtime, &id, "first", Some("same"), true)
            .await
            .unwrap();
    }
    let conflict = fixture
        .service
        .accept_initial_input(&fixture.runtime, &id, "changed", Some("same"), true)
        .await
        .unwrap_err();
    assert_eq!(conflict.code(), SwarmError::input_conflict("same").code());
    let busy = fixture
        .service
        .accept_initial_input(&fixture.runtime, &id, "new", Some("different"), true)
        .await
        .unwrap_err();
    assert_eq!(busy.code(), SwarmError::turn_in_progress().code());
    assert_eq!(fixture.handoff.unwrap().pending(), 1);
}

impl AcpSwarmService {
    /// Connect a test host with a known shutdown report to an existing executor.
    pub(crate) fn install_test_host(&self, id: &LogicalId, confirmed: bool) -> Arc<ItemLog> {
        let hub = self.hub_for(id.as_str());
        let log = Arc::new(ItemLog::new(
            id.as_str(),
            Arc::clone(&self.store),
            hub.sender(),
            hub.tail(),
        ));
        let (client, _server) = mpsc_transport_pair();
        let child = if confirmed {
            AcpChild::for_test_complete(Arc::new(client), "sess-confirmed")
        } else {
            AcpChild::for_test_unconfirmed(Arc::new(client), "sess-unconfirmed")
        };
        self.publish_runtime(Arc::new(SessionRuntime::new(
            Arc::new(child),
            Arc::clone(&log),
        )));
        log
    }
}

#[tokio::test]
async fn expired_artifact_binding_replaces_only_idle_confirmed_hosts() {
    let fixture = fixture(false, false, false, Vec::new()).await;
    let service = &fixture.service;
    let id = logical_id();
    assert!(!fixture.runtime.artifact_refresh_due());
    let mut runtime =
        SessionRuntime::new(Arc::clone(&fixture.runtime.child), Arc::clone(&fixture.log));
    runtime.artifact_expires_at = Some(crate::domain::official::unix_now() + 7200);
    assert!(!runtime.artifact_refresh_due());
    runtime.artifact_expires_at = Some(crate::domain::official::unix_now() + 60);
    assert!(runtime.artifact_refresh_due());
    runtime.artifact_expires_at = Some(1);
    let runtime = Arc::new(runtime);
    service.publish_runtime(Arc::clone(&runtime));
    let (background, worker) = answer_background_probes(Arc::clone(&fixture.server));
    background.set(1);
    runtime.set_pending_background(1);
    assert!(service.ensure_live(&id).await.unwrap());
    assert!(service.is_live(&id));
    background.set(0);
    let error = service
        .ensure_live(&id)
        .await
        .expect_err("cannot replace unconfirmed host");
    assert_eq!(error.details()["reason"], "stop_unconfirmed");
    assert!(!service.is_live(&id));
    worker.abort();
}

/// 后台探测失败不合成 pending=1：有界重试 + 退避，预算耗尽后升级停止宿主。
#[tokio::test(start_paused = true)]
async fn idle_retirement_backs_off_then_escalates_unconfirmed_background() {
    use super::session_runtime::BackgroundProbe;
    let fixture = fixture(true, false, false, Vec::new()).await;
    fixture.runtime.set_pending_background(1);
    let requests = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&requests);
    let server = Arc::clone(&fixture.server);
    let responder = tokio::spawn(async move {
        while let Some(message) = server.recv().await {
            let peri_acp::transport::types::IncomingMessage::Request { id, method, .. } = message
            else {
                continue;
            };
            if method == "session/bg-tasks" {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = server
                    .send_response(id, Err(AcpError::new(-32603, "host unavailable")))
                    .await;
            }
        }
    });

    let now = tokio::time::Instant::now();
    assert_eq!(
        fixture
            .runtime
            .probe_background(now, Duration::from_secs(2))
            .await,
        BackgroundProbe::Unconfirmed { attempts: 1 }
    );
    assert_eq!(
        fixture.runtime.pending_background(),
        1,
        "未知不得把末次宿主快照改写成其它值"
    );
    // 退避窗口内不重复 RPC。
    assert_eq!(
        fixture
            .runtime
            .probe_background(now, Duration::from_secs(2))
            .await,
        BackgroundProbe::Unconfirmed { attempts: 1 }
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    let blockers = expect_blocked(idle(&fixture.service).await);
    assert!(blockers.background_unconfirmed, "未知作为独立阻断项");
    assert_eq!(blockers.pending_background, 1, "保留末次快照而不是合成");
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "退避期间空闲检查不再发起 RPC"
    );

    tokio::time::advance(Duration::from_secs(5)).await;
    let blockers = expect_blocked(idle(&fixture.service).await);
    assert!(blockers.background_unconfirmed);
    assert_eq!(requests.load(Ordering::SeqCst), 2);

    tokio::time::advance(Duration::from_secs(15)).await;
    match idle(&fixture.service).await {
        RetirementOutcome::Retired { reports } => {
            assert_eq!(reports.len(), 1);
            assert!(reports[0].complete);
        }
        other => panic!("bounded retries must escalate to retirement, got {other:?}"),
    }
    assert_eq!(requests.load(Ordering::SeqCst), 3, "有界探测次数");
    responder.abort();
    let _ = responder.await;
}

/// 成功确认空闲后租约内复用结果，不在每次检查时重复探测。
#[tokio::test(start_paused = true)]
async fn background_probe_lease_avoids_repeated_rpc_until_expiry() {
    use super::session_runtime::BackgroundProbe;
    let fixture = fixture(true, false, false, Vec::new()).await;
    fixture.runtime.set_pending_background(1);
    let requests = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&requests);
    let server = Arc::clone(&fixture.server);
    let responder = tokio::spawn(async move {
        while let Some(message) = server.recv().await {
            let peri_acp::transport::types::IncomingMessage::Request { id, method, .. } = message
            else {
                continue;
            };
            if method == "session/bg-tasks" {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = server
                    .send_response(id, Ok(json!({ "source": "live", "tasks": [] })))
                    .await;
            }
        }
    });

    let start = tokio::time::Instant::now();
    assert_eq!(
        fixture
            .runtime
            .probe_background(start, Duration::from_secs(2))
            .await,
        BackgroundProbe::Confirmed(0)
    );
    assert_eq!(fixture.runtime.pending_background(), 0);
    assert_eq!(
        fixture
            .runtime
            .probe_background(start + Duration::from_secs(1), Duration::from_secs(2))
            .await,
        BackgroundProbe::Confirmed(0)
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1, "租约内复用确认结果");

    assert_eq!(
        fixture
            .runtime
            .probe_background(start + Duration::from_secs(16), Duration::from_secs(2))
            .await,
        BackgroundProbe::Confirmed(0)
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2, "租约到期后重新核对");
    responder.abort();
    let _ = responder.await;
}
