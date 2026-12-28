use super::*;
use crate::actor::vault_mount::TestVault;
use crate::domain::{EnvironmentKind, EnvironmentRef, InputKind};
use crate::store::SwarmBindingRow;

// ── D4 waiting continuation ──────────────────────────────────────────────────

pub(super) fn waiting_running(request: &str, kind: &str, generation: &str) -> Value {
    json!({
        "sessionId": LOGICAL_ID,
        "update": {"sessionUpdate": "state_update", "state": "running"},
        "_meta": {
            "peri.requestId": request,
            "peri.generation": generation,
            "peri.runKind": kind,
        },
    })
}

pub(super) fn waiting_idle(request: &str, reason: &str, pending: bool) -> Value {
    json!({
        "sessionId": LOGICAL_ID,
        "update": {"sessionUpdate": "state_update", "state": "idle", "stopReason": reason},
        "_meta": {"peri.requestId": request, "peri.pendingContinuation": pending},
    })
}

pub(super) fn waiting_usage(input: u64, output: u64, request: &str) -> Value {
    json!({
        "sessionId": LOGICAL_ID,
        "update": {
            "sessionUpdate": "usage_update",
            "used": 10,
            "size": 100,
            "_meta": {
                "inputTokens": input,
                "outputTokens": output,
                "requestId": request,
                "model": "stub",
            },
        },
    })
}

/// 打开并结算一次 Attempt 为 `waiting`：保留 started_at/usage，无 live slot。
pub(super) async fn open_waiting_turn(fixture: &Fixture, request_id: &str, turn_id: &str) {
    fixture
        .log
        .begin_turn(request_id, turn_id)
        .await
        .expect("turn opens");
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running(request_id, "execution", "gen-1"),
        )
        .await;
    fixture
        .log
        .ingest("session/update", &chunk("waiting-first", "first"))
        .await;
    fixture
        .log
        .ingest("session/update", &waiting_usage(7, 3, "provider-1"))
        .await;
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle(request_id, "end_turn", true),
        )
        .await;
    assert!(
        fixture.log.is_waiting_turn(),
        "turn is waiting for continuation"
    );
    assert!(fixture.runtime.gate.slot().is_none(), "waiting has no slot");
}

#[tokio::test]
async fn waiting_steer_adopts_next_attempt_in_same_turn() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let before = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.status, crate::domain::TurnStatus::Waiting);

    let accepting = spawn_steer(
        &fixture.service,
        steer_submission("waiting-steer", "continue in the same turn"),
    );
    acknowledge_steer(&fixture.server, "waiting-steer").await;
    let accepted = bounded(accepting, "waiting steer accepted")
        .await
        .unwrap()
        .expect("a steer is admitted during waiting");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert_eq!(fixture.handoff.pending(), 0, "no new turn is opened");
    assert!(
        fixture.log.steer_pending(),
        "the steer claimed the open turn"
    );

    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running("queued-2", "queued", "gen-2"),
        )
        .await;
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::InProgress,
        "waiting -> in_progress resumes the original turn"
    );
    fixture
        .log
        .ingest("session/update", &chunk("waiting-second", "second"))
        .await;
    fixture
        .log
        .ingest("session/update", &waiting_usage(5, 2, "provider-2"))
        .await;
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle("queued-2", "end_turn", false),
        )
        .await;

    let completed = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.status, crate::domain::TurnStatus::Completed);
    assert_eq!(completed.started_at, before.started_at);
    assert_eq!(completed.usage.unwrap()["input_tokens"], 12);
    let turns = fixture
        .store
        .swarm_turn_page(
            LOGICAL_ID,
            &crate::domain::TurnsWindow {
                order: crate::domain::ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(turns.len(), 1, "the steer never creates a second turn");
    assert_eq!(turns[0].turn_id, "turn_1");
}

#[tokio::test]
async fn waiting_normal_input_returns_turn_in_progress() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;

    let mut normal = steer_submission("waiting-normal", "new request");
    normal.mode = InputMode::Turn;
    let error = bounded(
        fixture.service.accept_input(&logical_id(), normal),
        "normal input while waiting",
    )
    .await
    .expect_err("a waiting turn still owns the session");
    assert_eq!(error.code(), ErrorCode::TurnInProgress);
    assert_eq!(error.kind(), ErrorKind::Conflict);
    assert_eq!(error.details()["suggest"], "steer");
    assert_eq!(fixture.handoff.pending(), 0);
    assert_no_host_request(&fixture.server);
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Waiting
    );
}

#[tokio::test]
async fn waiting_attempt_closed_releases_slot_while_turn_stays_open() {
    let fixture = fixture(false).await;
    let mut input = steer_submission("waiting-lease", "wait after attempt");
    input.mode = InputMode::Turn;
    bounded(
        fixture.service.accept_input(&logical_id(), input),
        "accept turn",
    )
    .await
    .unwrap();
    let turn_id = crate::domain::turn_id_for_input("waiting-lease");
    let handoff = Arc::clone(&fixture.handoff);
    let running = tokio::spawn(async move { handoff.run_next().await.expect("queued turn") });
    let (prompt, params) = host_request(&fixture.server, "_peri/attempt").await;
    let request_id = params["requestId"]
        .as_str()
        .expect("prompt request id")
        .to_owned();
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running(&request_id, "execution", "gen-1"),
        )
        .await;
    host_ok(&fixture.server, prompt, json!({ "stopReason": "end_turn" })).await;
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle(&request_id, "end_turn", true),
        )
        .await;

    bounded(running, "turn job releases its slot")
        .await
        .unwrap()
        .expect("turn job result");
    assert!(
        fixture.runtime.gate.slot().is_none(),
        "the TurnLease releases the slot for a waiting turn"
    );
    assert!(fixture.log.has_open_turn(), "the waiting turn stays open");
    assert!(fixture.log.is_waiting_turn());
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, &turn_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Waiting
    );
    assert!(
        fixture
            .log
            .wait_attempt_closed(&request_id, Duration::from_millis(1))
            .await,
        "the attempt watch already reports the settled Attempt"
    );
}

fn cancel_submission(input_id: &str) -> InputSubmission {
    let mut control = steer_submission(input_id, "cancel");
    control.kind = InputKind::Control;
    control.mode = InputMode::Turn;
    control
}

async fn vault_fixture(closed_transport: bool) -> (Fixture, TestVault) {
    let env_id = "env_vlt_waiting_test";
    let store = Arc::new(MemorySwarmStore::new());
    let mut row = session_row(Vec::new());
    row.environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some(env_id.to_owned()),
    };
    let vault = TestVault::new(LOGICAL_ID, &row.root_session_id, env_id);
    store.swarm_upsert_session(row).await.expect("session row");
    store
        .swarm_put_binding(SwarmBindingRow {
            logical_env_id: env_id.to_owned(),
            logical_id: LOGICAL_ID.to_owned(),
            sandbox_id: vault.identity.sandbox_id.clone(),
            workspace_path: vault.identity.workspace_path.clone(),
            sandbox_root: "/workspace".to_owned(),
            settings_profile: None,
            token_file: None,
            last_run_id: None,
            last_used_at: "2026-11-21T00:00:00Z".to_owned(),
        })
        .await
        .expect("binding");
    store
        .swarm_vaults()
        .expect("vault store")
        .put_mount(
            crate::vaults::model::SealedMount::empty(vault.mount.clone()).expect("empty mount"),
            &vault.identity,
            None,
        )
        .await
        .expect("mount");
    let handoff = Arc::new(ManualHandoff::new());
    let service = Arc::new(
        AcpSwarmService::new(
            Arc::clone(&store) as Arc<dyn SwarmStore>,
            ActorServiceConfig::cluster_closed(),
        )
        .with_manual_handoff(Arc::clone(&handoff)),
    );
    let hub = service.hub_for(LOGICAL_ID);
    let log = Arc::new(ItemLog::new(
        LOGICAL_ID,
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        hub.sender(),
        hub.tail(),
    ));
    let (client, server) = mpsc_transport_pair();
    if closed_transport {
        client.close();
    }
    let child = AcpChild::for_test(Arc::new(client), "sess-approval-test");
    let mut runtime = SessionRuntime::new(Arc::new(child), Arc::clone(&log));
    runtime.vault = Some(vault.live.clone());
    let runtime = Arc::new(runtime);
    service.publish_runtime(Arc::clone(&runtime));
    (
        Fixture {
            service,
            log,
            store,
            runtime,
            handoff,
            server,
        },
        vault,
    )
}

async fn wait_for_vault_releases(vault: &TestVault, expected: usize) {
    bounded(
        async {
            while vault.releases() < expected {
                tokio::task::yield_now().await;
            }
        },
        "vault hold released",
    )
    .await;
}

async fn dispatch_waiting_vault_steer(
    fixture: &Fixture,
    input_id: &str,
) -> crate::actor::reader::SteerReservation {
    let submission = steer_submission(input_id, "vault waiting steer");
    let reservation = fixture.log.note_steer_for("turn_1");
    assert!(
        matches!(
            reservation,
            crate::actor::reader::SteerReservation::Reserved(_)
        ),
        "the waiting turn must reserve the steer: {reservation:?}"
    );
    let fingerprint = submission.fingerprint();
    let logical_id = logical_id();
    let (result, ()) = tokio::join!(
        AcpSwarmService::persist_and_dispatch_steer(
            fixture.store.as_ref() as &dyn SwarmStore,
            &fixture.runtime,
            &logical_id,
            &submission,
            &fingerprint,
            "turn_1",
        ),
        async {
            acknowledge_steer(&fixture.server, input_id).await;
        }
    );
    result.expect("waiting vault steer dispatched");
    tokio::task::yield_now().await;
    reservation
}

#[tokio::test]
async fn waiting_cancel_waits_for_steer_handoff_and_never_leaves_a_ghost_turn() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let steer_guard = fixture.runtime.gate.steer().lock().await;
    assert!(matches!(
        fixture.log.note_steer_for("turn_1"),
        crate::actor::reader::SteerReservation::Reserved(_)
    ));

    let id = logical_id();
    let mut cancel = std::pin::pin!(fixture.service.cancel_turn(&id, None));
    assert!(
        futures::poll!(cancel.as_mut()).is_pending(),
        "waiting cancel must queue behind the in-flight steer handoff"
    );
    assert!(fixture.log.is_waiting_turn());
    assert!(fixture.log.has_open_turn());
    assert_no_host_request(&fixture.server);
    fixture
        .log
        .record_user_input(Some("steer-handoff"), "steer")
        .await
        .expect("handoff item");

    drop(steer_guard);
    bounded(cancel, "waiting cancel returns after the handoff")
        .await
        .expect("cancel result");
    let notification = bounded(fixture.server.recv(), "waiting cancel reaches the host")
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );
    let cancelled = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.status, crate::domain::TurnStatus::Cancelled);
    assert!(!fixture.log.has_open_turn());
    assert!(!fixture.log.is_waiting_turn());

    // A queued run arriving after the cancel is unowned; it must not mint a
    // ghost open turn and block later input with 409.
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running("queued-late", "queued", "gen-late"),
        )
        .await;
    assert!(!fixture.log.has_open_turn());
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Cancelled
    );
    let mut next = steer_submission("after-cancel", "new turn");
    next.mode = InputMode::Turn;
    bounded(
        fixture.service.accept_input(&logical_id(), next),
        "a new turn is admitted after the cancelled handoff",
    )
    .await
    .expect("no ghost turn blocks the next input");
}

#[tokio::test]
async fn cancel_turn_closes_an_active_no_slot_continuation_and_waits_terminal() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let before = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running("cont-1", "continuation", "gen-2"),
        )
        .await;
    assert_eq!(fixture.log.active_request().as_deref(), Some("cont-1"));
    assert!(fixture.runtime.gate.slot().is_none());
    let service = Arc::clone(&fixture.service);
    let cancel = tokio::spawn(async move { service.cancel_turn(&logical_id(), None).await });
    let notification = bounded(fixture.server.recv(), "cancel reaches the host")
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );
    assert!(!cancel.is_finished(), "cancel waits for the active attempt");
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle("cont-1", "cancelled", false),
        )
        .await;
    bounded(cancel, "cancel observes the terminal")
        .await
        .unwrap()
        .expect("cancel result");
    let turn = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn.status, crate::domain::TurnStatus::Cancelled);
    assert_eq!(turn.started_at, before.started_at);
    assert_eq!(turn.usage, before.usage);
    assert!(!fixture.log.has_open_turn());
}

#[tokio::test]
async fn wait_cancel_retries_when_adoption_resumes_the_turn_first() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let terminal = fixture.log.lock_terminal().await;
    let adopt = tokio::spawn({
        let log = Arc::clone(&fixture.log);
        async move {
            log.ingest(
                "session/update",
                &waiting_running("cont-1", "continuation", "gen-2"),
            )
            .await;
        }
    });
    tokio::task::yield_now().await;
    let service = Arc::clone(&fixture.service);
    let cancel = tokio::spawn(async move { service.cancel_turn(&logical_id(), None).await });
    tokio::task::yield_now().await;
    drop(terminal);

    bounded(adopt, "adoption completes").await.unwrap();
    let notification = bounded(fixture.server.recv(), "cancel reaches the resumed attempt")
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );
    assert!(!cancel.is_finished(), "cancel still waits for the terminal");
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle("cont-1", "cancelled", false),
        )
        .await;
    bounded(cancel, "cancel observes the terminal")
        .await
        .unwrap()
        .expect("cancel result");
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Cancelled
    );
}

#[tokio::test]
async fn cancel_control_retries_when_adoption_resumes_the_turn_first() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let terminal = fixture.log.lock_terminal().await;
    let adopt = tokio::spawn({
        let log = Arc::clone(&fixture.log);
        async move {
            log.ingest(
                "session/update",
                &waiting_running("cont-1", "continuation", "gen-2"),
            )
            .await;
        }
    });
    tokio::task::yield_now().await;
    let service = Arc::clone(&fixture.service);
    let cancel = tokio::spawn(async move {
        service
            .accept_input(&logical_id(), cancel_submission("cancel-adopt"))
            .await
    });
    tokio::task::yield_now().await;
    drop(terminal);

    bounded(adopt, "adoption completes").await.unwrap();
    let notification = bounded(fixture.server.recv(), "cancel reaches the resumed attempt")
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );
    assert!(
        !cancel.is_finished(),
        "cancel control waits for the terminal"
    );
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle("cont-1", "cancelled", false),
        )
        .await;
    let outcome = bounded(cancel, "cancel control observes the terminal")
        .await
        .unwrap()
        .expect("cancel accepted");
    assert_eq!(outcome.disposition, Disposition::Inserted);
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Cancelled
    );
}

#[tokio::test]
async fn stale_expected_cancel_does_not_touch_a_new_attempt_or_turn() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    bounded(
        fixture.service.cancel_turn(&logical_id(), Some("req-1")),
        "stale expected on a waiting turn is a no-op",
    )
    .await
    .unwrap();
    assert!(fixture.log.is_waiting_turn());
    assert_no_host_request(&fixture.server);

    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running("cont-1", "continuation", "gen-2"),
        )
        .await;
    bounded(
        fixture.service.cancel_turn(&logical_id(), Some("req-1")),
        "stale expected does not cancel the new continuation",
    )
    .await
    .unwrap();
    assert_eq!(fixture.log.active_request().as_deref(), Some("cont-1"));
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::InProgress
    );
    assert_no_host_request(&fixture.server);

    fixture
        .log
        .ingest("session/update", &waiting_idle("cont-1", "end_turn", false))
        .await;
    open_turn(&fixture.runtime, "req-new", "turn_2").await;
    bounded(
        fixture.service.cancel_turn(&logical_id(), Some("cont-1")),
        "stale expected does not cancel the new turn",
    )
    .await
    .unwrap();
    assert!(fixture.runtime.gate.is_current("req-new"));
    assert_eq!(fixture.log.active_request().as_deref(), Some("req-new"));
    assert_no_host_request(&fixture.server);
}

#[tokio::test]
async fn waiting_steer_vault_hold_is_retained_until_cancel_releases_it() {
    let (fixture, vault) = vault_fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let _ = dispatch_waiting_vault_steer(&fixture, "vault-cancel").await;
    assert_eq!(vault.releases(), 0, "hold survives waiting steer admission");
    bounded(
        fixture.service.cancel_turn(&logical_id(), None),
        "waiting cancel returns",
    )
    .await
    .unwrap();
    wait_for_vault_releases(&vault, 1).await;
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Cancelled
    );
}

#[tokio::test]
async fn waiting_steer_vault_hold_is_released_on_failure_settlement() {
    let (fixture, vault) = vault_fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let _ = dispatch_waiting_vault_steer(&fixture, "vault-fail").await;
    assert_eq!(vault.releases(), 0);
    assert!(bounded(
        fixture.log.fail_waiting_recovery("execution_blocked"),
        "waiting turn fails"
    )
    .await
    .unwrap());
    wait_for_vault_releases(&vault, 1).await;
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Failed
    );
}

#[tokio::test]
async fn waiting_steer_vault_hold_is_released_on_dispatch_rollback() {
    let (fixture, vault) = vault_fixture(true).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let submission = steer_submission("vault-rollback", "closed transport");
    let fingerprint = submission.fingerprint();
    let error = AcpSwarmService::persist_and_dispatch_steer(
        fixture.store.as_ref() as &dyn SwarmStore,
        &fixture.runtime,
        &logical_id(),
        &submission,
        &fingerprint,
        "turn_1",
    )
    .await
    .expect_err("a closed transport rolls the handoff back");
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    wait_for_vault_releases(&vault, 1).await;
    assert!(fixture.log.is_waiting_turn());
}

#[tokio::test]
async fn waiting_steer_vault_hold_survives_adoption_until_the_attempt_ends() {
    let (fixture, vault) = vault_fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let _ = dispatch_waiting_vault_steer(&fixture, "vault-adopt").await;
    assert_eq!(vault.releases(), 0);
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running("queued-2", "queued", "gen-2"),
        )
        .await;
    assert_eq!(fixture.log.active_request().as_deref(), Some("queued-2"));
    tokio::task::yield_now().await;
    assert_eq!(vault.releases(), 0, "hold stays with the adopted attempt");
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle("queued-2", "end_turn", false),
        )
        .await;
    wait_for_vault_releases(&vault, 1).await;
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Completed
    );
}

#[tokio::test(start_paused = true)]
async fn waiting_steer_vault_hold_keeps_renewing_until_release() {
    let (fixture, vault) = vault_fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let _ = dispatch_waiting_vault_steer(&fixture, "vault-renew").await;
    tokio::time::advance(Duration::from_secs(20)).await;
    tokio::task::yield_now().await;
    assert!(
        vault.renewals() >= 1,
        "the retained hold keeps renewing its lease"
    );
    bounded(
        fixture.service.cancel_turn(&logical_id(), None),
        "waiting cancel returns",
    )
    .await
    .unwrap();
    wait_for_vault_releases(&vault, 1).await;
    let after_release = vault.renewals();
    tokio::time::advance(Duration::from_secs(20)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        vault.renewals(),
        after_release,
        "a released hold stops renewing"
    );
}

#[tokio::test]
async fn active_slot_steer_vault_hold_stays_on_the_slot_until_it_closes() {
    let (fixture, vault) = vault_fixture(false).await;
    open_turn(&fixture.runtime, "req-live", "turn_slot").await;
    fixture
        .runtime
        .retain_steer_hold("req-live", vault.hold("slot-steer"));
    tokio::task::yield_now().await;
    assert_eq!(vault.releases(), 0);
    assert_eq!(
        fixture.runtime.gate.slot().expect("slot").steer_holds.len(),
        1
    );
    fixture.runtime.gate.clear();
    wait_for_vault_releases(&vault, 1).await;
}

#[tokio::test]
async fn cancel_turn_with_expected_closes_an_active_no_slot_continuation() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let before = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running("cont-1", "continuation", "gen-2"),
        )
        .await;
    let service = Arc::clone(&fixture.service);
    let cancel =
        tokio::spawn(async move { service.cancel_turn(&logical_id(), Some("cont-1")).await });
    let notification = bounded(fixture.server.recv(), "cancel reaches the host")
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );
    assert!(!cancel.is_finished(), "cancel waits for the active attempt");
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle("cont-1", "cancelled", false),
        )
        .await;
    bounded(cancel, "cancel observes the terminal")
        .await
        .unwrap()
        .expect("cancel result");
    let turn = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn.status, crate::domain::TurnStatus::Cancelled);
    assert_eq!(turn.started_at, before.started_at);
    assert_eq!(turn.usage, before.usage);
}

#[tokio::test]
async fn official_cancel_closes_an_active_no_slot_continuation() {
    let fixture = fixture(false).await;
    open_waiting_turn(&fixture, "req-1", "turn_1").await;
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_running("cont-1", "continuation", "gen-2"),
        )
        .await;
    let mut cancel = steer_submission("official-cancel", "cancel");
    cancel.kind = InputKind::CancelTurn {
        turn_id: "turn_1".to_owned(),
    };
    cancel.mode = InputMode::Turn;
    let service = Arc::clone(&fixture.service);
    let accepting = tokio::spawn(async move { service.accept_input(&logical_id(), cancel).await });
    let notification = bounded(fixture.server.recv(), "cancel reaches the host")
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );
    assert!(
        !accepting.is_finished(),
        "official cancel waits for the active attempt"
    );
    fixture
        .log
        .ingest(
            "session/update",
            &waiting_idle("cont-1", "cancelled", false),
        )
        .await;
    let outcome = bounded(accepting, "official cancel observes the terminal")
        .await
        .unwrap()
        .expect("cancel accepted");
    assert_eq!(outcome.disposition, Disposition::Inserted);
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::domain::TurnStatus::Cancelled
    );
    assert!(!fixture.log.has_open_turn());
}
