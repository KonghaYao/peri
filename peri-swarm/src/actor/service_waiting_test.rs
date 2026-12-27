use super::*;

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
