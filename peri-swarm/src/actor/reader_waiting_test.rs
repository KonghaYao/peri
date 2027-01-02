use super::*;

fn running(request: &str, kind: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": { "sessionUpdate": "state_update", "state": "running" },
        "_meta": { "peri.requestId": request, "peri.generation": "g", "peri.runKind": kind },
    })
}

fn idle(request: &str, reason: &str, pending: bool) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": { "sessionUpdate": "state_update", "state": "idle", "stopReason": reason },
        "_meta": { "peri.requestId": request, "peri.pendingContinuation": pending },
    })
}

fn usage(provider_request: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": { "sessionUpdate": "usage_update", "used": 10, "size": 100,
            "_meta": { "inputTokens": 7, "outputTokens": 3, "requestId": provider_request, "model": "stub" } },
    })
}

async fn turn(store: &dyn SwarmStore) -> crate::store::SwarmTurnRow {
    store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn waiting_attempt_preserves_turn_state_and_continues_output_index_and_usage() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &running("req-1", "execution"))
        .await;
    log.ingest("session/update", &chunk_for("first", "launched"))
        .await;
    log.ingest("session/update", &usage("provider-1")).await;
    let started = turn(store.as_ref()).await;
    log.ingest("session/update", &idle("req-1", "error", true))
        .await;

    let waiting = turn(store.as_ref()).await;
    assert_eq!(waiting.status, TurnStatus::Waiting);
    assert_eq!(waiting.started_at, started.started_at);
    assert_eq!(waiting.usage, started.usage);
    assert_eq!(waiting.completed_at, None);
    assert_eq!(waiting.error, None);
    assert!(log.has_open_turn());
    let lease = Arc::new(());
    let retained = Arc::downgrade(&lease);
    log.retain_open_turn("turn_1", lease);
    assert!(retained.upgrade().is_some());

    log.ingest("session/update", &running("req-2", "continuation"))
        .await;
    assert_eq!(turn(store.as_ref()).await.status, TurnStatus::InProgress);
    log.ingest("session/update", &chunk_for("first", "late"))
        .await;
    log.ingest("session/update", &chunk_for("second", "finished"))
        .await;
    log.ingest("session/update", &usage("provider-2")).await;
    log.ingest("session/update", &idle("req-2", "end_turn", false))
        .await;
    log.ingest("session/update", &idle("req-2", "end_turn", false))
        .await;
    let completed = turn(store.as_ref()).await;
    assert_eq!(completed.status, TurnStatus::Completed);
    assert!(retained.upgrade().is_none());
    assert!(completed.completed_at.is_some());
    assert_eq!(completed.started_at, started.started_at);
    assert_eq!(completed.usage.unwrap()["input_tokens"], 14);

    let seen = drain(&mut events);
    let messages = items(&seen);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].payload["text"], "launched");
    assert_eq!(messages[0].payload["outputIndex"], 0);
    assert_eq!(messages[1].payload["outputIndex"], 1);
    let official = official_types(&seen);
    for name in [
        "agent.session.turn.in_progress",
        "agent.session.turn.completed",
    ] {
        assert_eq!(official.iter().filter(|item| **item == name).count(), 1);
    }
    assert_eq!(
        seen.iter()
            .filter(|event| matches!(event, StreamEvent::Turn(_)))
            .count(),
        2
    );
}

#[tokio::test]
async fn cancellation_releases_the_waiting_turn_lease_and_rejects_late_handoff() {
    let Fixture { log, .. } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &idle("req-1", "end_turn", true))
        .await;
    let lease = Arc::new(());
    let retained = Arc::downgrade(&lease);
    log.retain_open_turn("turn_1", lease);
    assert!(retained.upgrade().is_some());
    assert!(log.cancel_waiting_turn("turn_1").await.unwrap());
    assert!(retained.upgrade().is_none());

    let late = Arc::new(());
    let released = Arc::downgrade(&late);
    log.retain_open_turn("turn_1", late);
    assert!(released.upgrade().is_none());
}

#[tokio::test]
async fn cancelled_idle_closes_turn_even_when_pending_continuation_true() {
    let Fixture { log, store, .. } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &idle("req-1", "cancelled", true))
        .await;
    assert_eq!(turn(store.as_ref()).await.status, TurnStatus::Cancelled);
    assert!(!log.has_open_turn());
}

#[tokio::test]
async fn unmatched_execution_during_waiting_is_not_adopted_and_writes_recovered_row() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &idle("req-1", "end_turn", true))
        .await;
    log.ingest("session/update", &running("cron", "execution"))
        .await;
    log.ingest("session/update", &chunk_for("cron", "cron output"))
        .await;
    log.ingest("session/update", &usage("cron-provider")).await;
    log.ingest("session/update", &idle("cron", "end_turn", false))
        .await;
    let waiting = turn(store.as_ref()).await;
    assert_eq!(waiting.status, TurnStatus::Waiting);
    assert!(waiting.usage.is_none());
    let messages = items(&drain(&mut events));
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].payload["recovered"], true);
    assert!(messages[0].payload.get("outputIndex").is_none());
    assert!(messages[0].payload.get("phase").is_none());

    log.ingest("session/update", &running("req-2", "continuation"))
        .await;
    log.ingest("session/update", &chunk_for("second", "finished"))
        .await;
    log.ingest("session/update", &idle("req-2", "end_turn", false))
        .await;
    assert_eq!(items(&drain(&mut events))[0].payload["outputIndex"], 0);
    assert_eq!(turn(store.as_ref()).await.status, TurnStatus::Completed);
}

#[tokio::test]
async fn late_continuation_after_terminal_does_not_reopen_or_pollute_usage() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &running("req-1", "execution"))
        .await;
    log.ingest("session/update", &chunk_for("first", "done"))
        .await;
    log.ingest("session/update", &usage("provider-1")).await;
    log.ingest("session/update", &idle("req-1", "end_turn", false))
        .await;
    let completed = turn(store.as_ref()).await;
    assert_eq!(completed.status, TurnStatus::Completed);
    let _ = drain(&mut events);

    log.ingest("session/update", &running("req-late", "continuation"))
        .await;
    log.ingest("session/update", &chunk_for("late-msg", "late output"))
        .await;
    log.ingest("session/update", &usage("provider-late")).await;
    log.ingest("session/update", &idle("req-late", "end_turn", false))
        .await;

    let after = turn(store.as_ref()).await;
    assert_eq!(after.status, TurnStatus::Completed);
    assert_eq!(after.completed_at, completed.completed_at);
    assert_eq!(after.usage.unwrap()["input_tokens"], 7);
    assert!(!log.has_open_turn());
    let seen = drain(&mut events);
    let messages = items(&seen);
    assert_eq!(messages.len(), 1, "late output is one recovered row");
    assert_eq!(messages[0].payload["recovered"], true);
    assert!(messages[0].payload.get("outputIndex").is_none());
    assert!(messages[0].payload.get("phase").is_none());
    assert!(
        official_types(&seen).is_empty(),
        "a late continuation emits no official frame: {seen:?}"
    );
    assert!(
        store
            .swarm_get_turn("agent-1", "turn_late")
            .await
            .unwrap()
            .is_none(),
        "a late continuation creates no turn"
    );
}

#[tokio::test]
async fn rehydrate_waiting_turn_from_persisted_row_keeps_output_index_and_identities() {
    let Fixture { log, store, .. } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &running("req-1", "execution"))
        .await;
    log.ingest("session/update", &chunk_for("first", "one"))
        .await;
    log.ingest("session/update", &chunk_for("second", "two"))
        .await;
    log.ingest("session/update", &usage("provider-1")).await;
    log.ingest("session/update", &idle("req-1", "end_turn", true))
        .await;
    let saved = turn(store.as_ref()).await;
    assert_eq!(saved.status, TurnStatus::Waiting);

    let (channel, mut events) = broadcast::channel(64);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));
    log.rehydrate_open_turn().await.unwrap();
    assert!(log.has_open_turn());
    assert!(log.is_waiting_turn());
    assert_eq!(log.accepted_turn_id().as_deref(), Some("turn_1"));

    log.ingest("session/update", &running("req-2", "continuation"))
        .await;
    // 已刷新的旧流被 closed 身份拒绝，不能污染下一 Attempt。
    log.ingest("session/update", &chunk_for("first", "late"))
        .await;
    log.ingest("session/update", &chunk_for("third", "three"))
        .await;
    log.ingest("session/update", &usage("provider-2")).await;
    log.ingest("session/update", &idle("req-2", "end_turn", false))
        .await;

    let rows = store.swarm_items_after("agent-1", 0, 50).await.unwrap();
    let assistant: Vec<_> = rows
        .iter()
        .filter(|row| row.payload["role"] == "assistant")
        .collect();
    assert_eq!(
        assistant.len(),
        3,
        "two flushed + one resumed: {assistant:?}"
    );
    assert_eq!(assistant[0].payload["messageId"], "first");
    assert_eq!(assistant[0].payload["outputIndex"], 0);
    assert_eq!(assistant[0].payload["text"], "one");
    assert_eq!(assistant[1].payload["messageId"], "second");
    assert_eq!(assistant[1].payload["outputIndex"], 1);
    assert_eq!(assistant[2].payload["messageId"], "third");
    assert_eq!(assistant[2].payload["outputIndex"], 2);
    let completed = turn(store.as_ref()).await;
    assert_eq!(completed.status, TurnStatus::Completed);
    assert_eq!(completed.started_at, saved.started_at);
    assert_eq!(completed.usage.unwrap()["input_tokens"], 14);
    let resumed = items(&drain(&mut events));
    assert!(
        resumed
            .iter()
            .all(|item| item.payload["messageId"] != "first"),
        "the late chunk of a closed stream is dropped: {resumed:?}"
    );
}

#[tokio::test]
async fn finish_recovered_root_does_not_mark_waiting_turn_idle() {
    let Fixture { log, store, .. } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &running("req-1", "execution"))
        .await;
    log.ingest("session/update", &idle("req-1", "end_turn", true))
        .await;
    log.finish_recovered_root().await;
    assert_eq!(turn(store.as_ref()).await.status, TurnStatus::Waiting);
    assert_eq!(
        store
            .swarm_get_session("agent-1")
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::Running,
        "finish_recovered_root must not send a waiting turn to idle"
    );

    assert!(log
        .fail_waiting_recovery("execution_blocked")
        .await
        .unwrap());
    let failed = turn(store.as_ref()).await;
    assert_eq!(failed.status, TurnStatus::Failed);
    assert!(failed.started_at.is_some());
    assert_eq!(
        failed.error.as_ref().unwrap()["message"],
        "session recovery failed: execution_blocked"
    );
    assert_eq!(
        store
            .swarm_get_session("agent-1")
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::Failed
    );
    log.finish_recovered_root().await;
    assert_eq!(
        store
            .swarm_get_session("agent-1")
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::Failed,
        "the settled failed state is not overwritten"
    );
}

#[tokio::test]
async fn late_idle_after_rehydrate_without_matching_running_keeps_waiting() {
    let Fixture { log, store, .. } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &running("req-1", "execution"))
        .await;
    log.ingest("session/update", &chunk_for("first", "done"))
        .await;
    log.ingest("session/update", &usage("provider-1")).await;
    log.ingest("session/update", &idle("req-1", "end_turn", true))
        .await;
    let saved = turn(store.as_ref()).await;
    assert_eq!(saved.status, TurnStatus::Waiting);

    let (channel, mut events) = broadcast::channel(64);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));
    log.rehydrate_open_turn().await.unwrap();
    assert!(log.has_open_turn());
    assert!(log.is_waiting_turn());
    assert_eq!(log.active_request(), None);

    // The continuation's running frame predates the restart; only its idle
    // arrives. Swarm must not guess ownership from that idle.
    log.ingest("session/update", &idle("req-late", "end_turn", false))
        .await;

    let after = turn(store.as_ref()).await;
    assert_eq!(after.status, TurnStatus::Waiting);
    assert_eq!(after.completed_at, None);
    assert_eq!(after.error, None);
    assert_eq!(after.started_at, saved.started_at);
    assert_eq!(after.usage, saved.usage);
    assert!(log.has_open_turn());
    assert!(log.is_waiting_turn());
    assert_eq!(log.active_request(), None);
    let seen = drain(&mut events);
    assert!(items(&seen).is_empty(), "no item is written: {seen:?}");
    assert!(
        official_types(&seen).is_empty(),
        "no terminal frame: {seen:?}"
    );
}

#[tokio::test]
async fn settle_interrupted_turn_rehydrates_waiting_turn_into_memory() {
    use crate::store::SwarmTurnRow;

    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row())
        .await
        .expect("session row");
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: "agent-1".to_owned(),
            turn_id: "turn_1".to_owned(),
            status: TurnStatus::InProgress,
            created_at: 100,
            started_at: Some(100),
            completed_at: None,
            error: None,
            usage: Some(json!({ "input_tokens": 5 })),
            subagent_id: None,
        })
        .await
        .expect("open turn");
    let (channel, _events) = broadcast::channel(64);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));
    log.settle_interrupted_turn().await.unwrap();

    let row = turn(store.as_ref()).await;
    assert_eq!(row.status, TurnStatus::Waiting);
    assert_eq!(row.started_at, Some(100));
    assert_eq!(row.usage.unwrap()["input_tokens"], 5);
    assert!(log.has_open_turn());
    assert!(log.is_waiting_turn());
    assert_eq!(log.accepted_turn_id().as_deref(), Some("turn_1"));
    assert_eq!(log.active_request(), None);
}
