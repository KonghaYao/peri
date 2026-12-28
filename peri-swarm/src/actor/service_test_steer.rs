//! Steer admission and dispatch tests.
//!
//! Child module of `service_test.rs`; shares its fixtures and helpers.

use super::super::ChildSpec;
use super::*;

#[tokio::test]
async fn an_accepted_steer_is_dispatched_with_the_admission_turn() {
    let Fixture {
        service,
        runtime,
        server,
        handoff,
        ..
    } = fixture(false).await;
    open_turn(&runtime, "req-live", "turn_active").await;
    let responder = tokio::spawn(async move {
        acknowledge_steer(&server, "u1").await;
        server
    });

    let accepted = bounded(
        service.accept_input(&logical_id(), steer_submission("u1", "first")),
        "steer acceptance does not wait for a turn terminal",
    )
    .await
    .expect("an input admitted into the open turn is accepted");
    assert_eq!(accepted.input_id, "u1");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert_eq!(handoff.pending(), 0, "a steer does not open a new turn");
    let server = bounded(responder, "the host reports the dispatch")
        .await
        .expect("responder joined");
    assert_no_host_request(&server);
    assert_eq!(runtime.log.steer_generation(), 1);
    assert!(runtime.log.steer_pending());
    assert_eq!(runtime.log.active_turn().as_deref(), Some("req-live"));
}

/// 第 12 轮（C3）：准入快照里的 turn 在等待 steer 锁期间被替换时，handoff 在锁内拒绝且
/// 零写入。交错是确定性的：测试先持有 `runtime.steer`，`steer_waiting` 通知证明调用方已读完
/// 准入快照（`req-1`）并停在锁上；随后关闭 `req-1`、打开替换者并在 `admission` 内发布
/// `req-2`，再放锁。拒绝后同一 `inputId`/fingerprint 在当前 running turn 上重试必须被真正
/// 派发——receipt 未写，所以 `existing_input` 不会把这次重试当成已受理。
///
/// 正例（`an_accepted_steer_is_dispatched_with_the_admission_turn`）抓“准入 turn 常量”
/// 变异；本条不抓：常量实参在这里同样返回 `turn_in_progress`。
#[tokio::test]
async fn a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected() {
    let Fixture {
        service,
        runtime,
        store,
        server,
        handoff,
        ..
    } = fixture(false).await;
    open_turn(&runtime, "req-1", "turn_1").await;

    let steer_guard = runtime.gate.steer().lock().await;
    let submission = steer_submission("u1", "stale");
    let accepting = spawn_steer(&service, submission.clone());
    wait_for_steer_lock(&runtime).await;
    assert!(
        runtime.gate.admission().try_lock().is_ok(),
        "the caller queues on the steer lock only after releasing admission"
    );

    // `begin_turn` 拒绝已打开的 turn，因此先关闭 `req-1`（真实关闭路径取走 `turn_id`），
    // 再打开替换者并在 `admission` 内发布 slot。`accept_input` 已释放 admission，顺序无竞态。
    close_first_turn(&runtime).await;
    runtime
        .log
        .begin_turn("req-2", "turn_2")
        .await
        .expect("replacement turn opens");
    {
        let _admission = runtime.gate.admission().lock().await;
        runtime.gate.publish(TurnSlot {
            request_id: "req-2".to_owned(),
            started_at: "2026-11-24T00:00:00Z".to_owned(),
            steer_holds: Vec::new(),
        });
    }
    drop(steer_guard);

    let error = bounded(accepting, "the parked handoff is released")
        .await
        .expect("accept task")
        .expect_err("an input admitted into the replaced turn is rejected");
    assert_eq!(error.code(), ErrorCode::TurnInProgress);
    assert_eq!(error.kind(), ErrorKind::Conflict);
    assert_eq!(
        error.details().get("suggest"),
        None,
        "the admitted turn ended: the same inputId may be retried, steering is not the fix"
    );
    assert_no_host_request(&server);
    assert_unwritten(&store, "u1").await;
    assert_eq!(
        runtime.log.steer_generation(),
        0,
        "a rejected steer reserves no generation"
    );
    assert!(
        !runtime.log.steer_pending(),
        "a rejected steer must not own the replacement turn"
    );
    assert_eq!(
        runtime.log.active_turn().as_deref(),
        Some("req-2"),
        "the replacement turn keeps the session"
    );

    // 零写入让同一 inputId 的重试在当前 turn 上重新准入并被派发。
    let retry = spawn_steer(&service, submission.clone());
    acknowledge_steer(&server, "u1").await;
    let accepted = bounded(retry, "the same inputId is retried into the current turn")
        .await
        .expect("retry joined")
        .expect("a clean rejection leaves the inputId retryable");
    assert_eq!(accepted.input_id, "u1");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert_eq!(handoff.pending(), 0, "a steer does not open a new turn");
    assert_written(&store, &submission).await;
    assert_eq!(runtime.log.steer_generation(), 1);
    assert!(runtime.log.steer_pending());
    assert_eq!(runtime.log.active_turn().as_deref(), Some("req-2"));
    assert_no_host_request(&server);
}

/// 同 id 并发对：同一 running turn、同 id/fingerprint 的两个受理恰好一个 `Inserted`，
/// 另一个在锁内看到 receipt 返回 `Existing`。断言只有一条 receipt、一条 user item、
/// 一次 enqueue/dispatch，且重复受理不额外预留 generation（task 内的同 id 预检查）。
#[tokio::test]
async fn concurrent_duplicates_of_one_input_dispatch_once() {
    let Fixture {
        service,
        runtime,
        store,
        server,
        handoff,
        ..
    } = fixture(false).await;
    open_turn(&runtime, "req-1", "turn_1").await;
    let submission = steer_submission("u1", "same");
    let first = spawn_steer(&service, submission.clone());
    let second = spawn_steer(&service, submission.clone());

    // 恰好一组 snapshot/enqueue/dispatch：重复者不允许再发 host RPC。
    acknowledge_steer(&server, "u1").await;
    let first = bounded(first, "the first duplicate returns")
        .await
        .expect("first joined")
        .expect("first accepted");
    let second = bounded(second, "the second duplicate returns")
        .await
        .expect("second joined")
        .expect("second accepted");

    assert_eq!(first.input_id, "u1");
    assert_eq!(second.input_id, "u1");
    let inserted = [first.disposition, second.disposition]
        .into_iter()
        .filter(|disposition| *disposition == Disposition::Inserted)
        .count();
    assert_eq!(inserted, 1, "exactly one duplicate inserts the receipt");
    assert_eq!(
        [first.disposition, second.disposition]
            .into_iter()
            .filter(|disposition| *disposition == Disposition::Existing)
            .count(),
        1,
        "the other duplicate sees the receipt instead of dispatching again"
    );
    assert_eq!(handoff.pending(), 0, "duplicates must not open turns");
    assert_written(&store, &submission).await;
    assert_eq!(
        runtime.log.steer_generation(),
        1,
        "a same-id replay must not reserve a second generation"
    );
    assert!(runtime.log.steer_pending());
    assert_eq!(runtime.log.active_turn().as_deref(), Some("req-1"));
    assert_no_host_request(&server);
}

/// `NoTurn` 回退：准入 turn 在 handoff 前结束且没有替换者时，输入按普通 turn 受理——
/// 写 receipt 与 user item，把执行留给调用方（`accepted turn`），不占 generation、不派发。
#[tokio::test]
async fn a_steer_whose_turn_ends_before_the_handoff_becomes_a_new_turn() {
    let Fixture {
        service,
        runtime,
        store,
        server,
        handoff,
        ..
    } = fixture(false).await;
    open_turn(&runtime, "req-1", "turn_1").await;

    let steer_guard = runtime.gate.steer().lock().await;
    let submission = steer_submission("u1", "fallback");
    let accepting = spawn_steer(&service, submission.clone());
    wait_for_steer_lock(&runtime).await;
    assert!(runtime.gate.admission().try_lock().is_ok());
    close_first_turn(&runtime).await;
    drop(steer_guard);

    let accepted = bounded(accepting, "the handoff falls back")
        .await
        .expect("accept task")
        .expect("a closed turn without a replacement falls back to a normal turn");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert_eq!(
        handoff.pending(),
        1,
        "the caller runs the fallback turn after 202"
    );
    assert_written(&store, &submission).await;
    assert_eq!(
        runtime.log.steer_generation(),
        0,
        "the fallback runs as a normal turn, not as a steer"
    );
    assert!(!runtime.log.steer_pending());
    assert_eq!(runtime.log.active_turn(), None);
    assert_no_host_request(&server);
}

/// `NoTurn` 回退与一个后继 turn 的启动竞争：测试持有 `admission`，调用方从 handoff 返回后
/// 只能停在回退的 admission 上；期间 `begin_turn("req-2")` 并发布 slot，再放锁。
/// 输入必须被拒绝且零写入（不派发、不写 receipt、不写 user item）。
#[tokio::test]
async fn a_steer_whose_turn_ends_while_a_replacement_starts_is_rejected_without_writing() {
    let Fixture {
        service,
        runtime,
        store,
        server,
        ..
    } = fixture(false).await;
    open_turn(&runtime, "req-1", "turn_1").await;

    let steer_guard = runtime.gate.steer().lock().await;
    let submission = steer_submission("u1", "raced");
    let accepting = spawn_steer(&service, submission.clone());
    wait_for_steer_lock(&runtime).await;
    assert!(runtime.gate.admission().try_lock().is_ok());
    close_first_turn(&runtime).await;

    // 先占住 admission：handoff 返回 `NoTurn` 后，调用方的回退只能停在这里。
    let admission = runtime.gate.admission().lock().await;
    drop(steer_guard);
    // 取得 steer 锁证明调用方已把 guard 交给 handoff 任务且该任务已结束
    // （否则这里会与 handoff 竞争，恰好证明它还没返回）。
    let handoff_done = bounded(
        runtime.gate.steer().lock(),
        "the handoff released the steer lock",
    )
    .await;
    drop(handoff_done);

    // 仍在 admission 内启动并发布替换 turn。
    open_turn(&runtime, "req-2", "turn_2").await;
    drop(admission);

    let error = bounded(
        accepting,
        "the fallback re-enters admission and is rejected",
    )
    .await
    .expect("accept task")
    .expect_err("a replacement turn owns the session");
    assert_eq!(error.code(), ErrorCode::TurnInProgress);
    assert_eq!(error.kind(), ErrorKind::Conflict);
    assert_eq!(error.details()["suggest"], "steer");
    assert_no_host_request(&server);
    assert_unwritten(&store, "u1").await;
    assert_eq!(runtime.log.steer_generation(), 0);
    assert!(!runtime.log.steer_pending());
    assert_eq!(runtime.log.active_turn().as_deref(), Some("req-2"));
}

/// F2: recovered root output is a custom item only. Replay neither attaches it
/// to the turn that preceded it nor derives an official item frame from it.
#[tokio::test]
async fn a_recovered_root_row_replays_without_a_turn() {
    let fixture = fixture(false).await;
    fixture
        .log
        .record_user_input(Some("in-1"), "hello")
        .await
        .expect("user item");
    fixture
        .log
        .begin_turn("prompt-1", "turn_1")
        .await
        .expect("turn");
    fixture
        .log
        .ingest("session/update", &chunk("msg-1", "answer"))
        .await;
    fixture
        .log
        .finish_turn("prompt-1", TurnOutcome::Completed("end_turn".to_owned()))
        .await;
    let cursor = fixture
        .store
        .swarm_last_seq(LOGICAL_ID)
        .await
        .expect("cursor");

    // Recovery buffered root output after the turn ended: no gateway turn.
    fixture
        .log
        .ingest("session/update", &chunk("msg-recovered", "recovered text"))
        .await;
    fixture.log.finish_recovered_root().await;

    let rows = fixture
        .store
        .swarm_items_after(LOGICAL_ID, 0, 500)
        .await
        .expect("items");
    let recovered = rows
        .iter()
        .find(|row| row.payload["messageId"] == json!("msg-recovered"))
        .expect("the recovered row is durable");
    assert_eq!(recovered.payload["complete"], json!(true));
    assert_eq!(recovered.payload["recovered"], json!(true));
    assert!(recovered.payload.get("phase").is_none());
    assert!(recovered.payload.get("outputIndex").is_none());

    // A window that starts after the closed turn contains the recovered row as
    // a custom item and nothing but the seeded terminal frames: no
    // `turn.item.*`/`content_part.*` may name it.
    let window = fixture
        .service
        .replay_after(&logical_id(), EventCursor::after(cursor))
        .await
        .expect("replay after the turn");
    let replayed: Vec<_> = window
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Item(item) => Some(item.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(replayed.len(), 1, "one custom item: {window:?}");
    assert_eq!(replayed[0].seq, recovered.seq);
    let window_types: Vec<_> = window
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(event) => Some(event.event_type()),
            _ => None,
        })
        .collect();
    assert!(
        window_types
            .iter()
            .all(|event_type| *event_type == "agent.session.turn.completed"
                || *event_type == "agent.session.idle"),
        "the recovered row produces no item frames: {window:?}"
    );

    // A full replay still ends the previous turn exactly once and never counts
    // the recovered row as an assistant output of it.
    let all = fixture
        .service
        .replay_after(&logical_id(), EventCursor::START)
        .await
        .expect("full replay");
    let official: Vec<_> = all
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(event) => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(
        official
            .iter()
            .filter(|event| event.event_type() == "agent.session.turn.item.done")
            .count(),
        1,
        "only the merged answer item is done: {all:?}"
    );
    assert_eq!(
        official
            .iter()
            .filter(|event| event.event_type() == "agent.session.turn.item.added")
            .count(),
        2,
        "one user item and one merged answer item: {all:?}"
    );
    let recovered_event_prefix = format!("evt_item_{}_", recovered.seq);
    assert!(
        official
            .iter()
            .all(|event| !event.event_id().contains(&recovered_event_prefix)),
        "no official frame is derived from the recovered row: {all:?}"
    );
    assert!(
        all.iter()
            .filter_map(StreamEvent::item_seq)
            .any(|seq| seq == recovered.seq),
        "the recovered row still replays as an item frame"
    );
}

/// F5: historical per-delta rows replay row by row (no folding); only the
/// `complete` row of the same item yields official frames.
#[tokio::test]
async fn a_historical_multi_row_item_replays_row_by_row_with_one_official_item() {
    let fixture = fixture(false).await;
    let item_id = "itim_hist";
    let rows = vec![
        SwarmItemRow {
            logical_id: LOGICAL_ID.to_owned(),
            seq: 1,
            item_id: "itim_input_hist".to_owned(),
            kind: ItemKind::Message,
            source: ItemSource::root(),
            payload: json!({ "role": "user", "text": "hi", "inputId": "hist" }),
            created_at: "2026-11-21T00:00:01Z".to_owned(),
            truncated: false,
        },
        SwarmItemRow {
            logical_id: LOGICAL_ID.to_owned(),
            seq: 2,
            item_id: item_id.to_owned(),
            kind: ItemKind::Message,
            source: ItemSource::root(),
            payload: json!({ "role": "assistant", "messageId": "msg-hist", "text": "he", "delta": true }),
            created_at: "2026-11-21T00:00:02Z".to_owned(),
            truncated: false,
        },
        SwarmItemRow {
            logical_id: LOGICAL_ID.to_owned(),
            seq: 3,
            item_id: item_id.to_owned(),
            kind: ItemKind::Message,
            source: ItemSource::root(),
            payload: json!({ "role": "assistant", "messageId": "msg-hist", "text": "llo", "delta": true }),
            created_at: "2026-11-21T00:00:03Z".to_owned(),
            truncated: false,
        },
        SwarmItemRow {
            logical_id: LOGICAL_ID.to_owned(),
            seq: 4,
            item_id: item_id.to_owned(),
            kind: ItemKind::Message,
            source: ItemSource::root(),
            payload: json!({ "role": "assistant", "messageId": "msg-hist", "text": "hello", "complete": true }),
            created_at: "2026-11-21T00:00:04Z".to_owned(),
            truncated: false,
        },
    ];
    fixture
        .store
        .swarm_append_items(&rows, None)
        .await
        .expect("historical rows");

    let backlog = fixture
        .service
        .subscribe_backlog(&logical_id(), EventCursor::START)
        .await
        .expect("replay");
    let replayed: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Item(item) => Some(item.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        replayed.iter().map(|item| item.seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4],
        "every historical row replays in seq order without folding: {backlog:?}"
    );
    assert_eq!(replayed[3].payload["text"], json!("hello"));

    let official: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(event) => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(
        official
            .iter()
            .filter(|event| event.event_type() == "agent.session.turn.item.done")
            .count(),
        1,
        "only the complete row produces the assistant item: {backlog:?}"
    );
    assert_eq!(
        official
            .iter()
            .filter(|event| event.event_type() == "agent.session.turn.item.added")
            .count(),
        2,
        "the user row and the one complete row, not the historical deltas: {backlog:?}"
    );
    assert!(
        official.iter().all(|event| {
            !event.event_id().contains("evt_item_2_") && !event.event_id().contains("evt_item_3_")
        }),
        "historical delta rows add no official frame: {backlog:?}"
    );
    let deltas: Vec<_> = official
        .iter()
        .filter_map(|event| match event {
            crate::domain::OfficialEvent::TurnOutputTextDelta {
                event_id,
                item_id,
                delta,
                output_index,
                ..
            } => Some((
                event_id.as_str(),
                item_id.as_str(),
                delta.as_str(),
                *output_index,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        deltas,
        [("evt_item_4_text_delta", item_id, "hello", 0)],
        "the complete row contributes one full-text delta, not historical chunk rows"
    );

    // A window that starts inside the historical item still announces the item
    // from its complete row; there is no chunk-boundary reconstruction.
    let middle = fixture
        .service
        .replay_after(&logical_id(), EventCursor::after(2))
        .await
        .expect("mid-item replay");
    let middle_official: Vec<_> = middle
        .iter()
        .filter_map(|event| match event {
            crate::domain::StreamEvent::Official(event) => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(
        middle_official
            .iter()
            .filter(|event| event.event_type() == "agent.session.turn.item.added")
            .count(),
        1,
        "the complete row still announces the item: {middle:?}"
    );
    let middle_deltas: Vec<_> = middle_official
        .iter()
        .filter_map(|event| match event {
            crate::domain::OfficialEvent::TurnOutputTextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(middle_deltas, ["hello"], "{middle:?}");
}

#[tokio::test]
async fn an_open_turn_without_a_slot_asks_the_caller_to_retry_instead_of_cancel() {
    let fixture = fixture(false).await;
    // 恢复窗口/旧 turn 提前释放：turn 仍打开，但没有可下发 `session/cancel` 的 slot。
    fixture
        .log
        .begin_turn("prompt-1", "turn_1")
        .await
        .expect("turn opens");
    assert!(fixture.log.has_open_turn());
    assert!(
        fixture.runtime.gate.slot().is_none(),
        "no admitted slot can receive the cancel"
    );

    let update = crate::service::SessionUpdateCommand {
        model: None,
        mcp_tools: None,
        metadata: crate::service::UpdateField::Keep,
        prompt_cache_options: crate::service::UpdateField::Keep,
        vault_ids: crate::vaults::session::VaultIds::Keep,
    };
    let error = fixture
        .service
        .update_session(&logical_id(), update)
        .await
        .expect_err("an open turn blocks the mutation");
    assert_eq!(error.kind(), ErrorKind::Conflict);
    assert_eq!(error.code(), ErrorCode::TurnInProgress);
    assert_eq!(
        error.details()["suggest"],
        "retry_later",
        "cancel is an accepted no-op without a slot"
    );
    assert_eq!(error.details()["reason"], "recovery_pending");
    assert!(
        error.details().get("event").is_none(),
        "no cancel entry point is advertised: {:?}",
        error.details()
    );
    assert!(error.message().contains("wait for recovery"));

    let error = fixture
        .service
        .delete_session(&logical_id())
        .await
        .expect_err("an open turn blocks the delete");
    assert_eq!(error.details()["suggest"], "retry_later");
    assert_eq!(error.code(), ErrorCode::TurnInProgress);
    // 拒绝不写状态：turn 仍在，会话行未被删除。
    assert!(fixture.log.has_open_turn());
    assert!(fixture
        .store
        .swarm_get_session(LOGICAL_ID)
        .await
        .unwrap()
        .is_some());
}

// ── deployment-owned session store ──────────────────────────────────────────

/// Both child shapes (create/`spawn_runtime` and reattach/`ensure_live`) go
/// through [`AcpSwarmService::child_config`]; neither may drop the shared
/// deployment handle and silently reopen a per-child store.
#[tokio::test]
async fn child_config_propagates_the_shared_handle_to_both_child_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = peri_resources::Resources::open_with(Some(dir.path().join("shared.db")))
        .await
        .expect("open the shared local store")
        .into_parts()
        .0;
    let service = AcpSwarmService::new_with_session_resources(
        Arc::new(MemorySwarmStore::new()) as Arc<dyn SwarmStore>,
        ActorServiceConfig::cluster_closed(),
        Some(Arc::clone(&shared)),
    );

    // `spawn_runtime` shape: reserved root id, no persisted model/instructions.
    let created = service.child_config(ChildSpec {
        logical_id: &LogicalId::parse("agent-create").expect("logical id"),
        cwd: std::path::PathBuf::from("/tmp/create"),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        workspace: None,
        root_session_id: "0192f0c5-0000-7000-8000-000000000010".to_owned(),
    });
    // `ensure_live` shape: values read back from the persisted row.
    let reattached = service.child_config(ChildSpec {
        logical_id: &LogicalId::parse("agent-reattach").expect("logical id"),
        cwd: std::path::PathBuf::from("/tmp/reattach"),
        model: Some("deployment-model".to_owned()),
        instructions: Some("persisted instructions".to_owned()),
        mcp_tools: vec![tool("server-a", json!("always"))],
        workspace: None,
        root_session_id: "0192f0c5-0000-7000-8000-000000000011".to_owned(),
    });

    for config in [created, reattached] {
        let propagated = config
            .session_resources
            .expect("the shared handle reaches every child");
        assert!(
            Arc::ptr_eq(&propagated, &shared),
            "the child must clone the deployment facade, not open its own"
        );
    }
}

/// A cold actor's subagent read must stay inside the deployment-wide facade.
/// The configured store path is deliberately unopenable, so falling back to the
/// per-actor read-only reader would surface `502 upstream_unavailable`.
#[tokio::test]
async fn subagent_reads_use_the_shared_facade_instead_of_opening_per_actor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = peri_resources::Resources::open_with(Some(dir.path().join("shared.db")))
        .await
        .expect("open the shared local store")
        .into_parts()
        .0;
    let blocker = dir.path().join("not-a-directory");
    std::fs::write(&blocker, b"blocker").expect("write the blocking file");
    let config = ActorServiceConfig {
        session_store: Some(
            peri_acp_types::session_store::SessionStoreDeployment::local_path(
                blocker.join("unreachable.db"),
            ),
        ),
        ..ActorServiceConfig::cluster_closed()
    };
    let service = AcpSwarmService::new_with_session_resources(
        Arc::new(MemorySwarmStore::new()) as Arc<dyn SwarmStore>,
        config,
        Some(Arc::clone(&shared)),
    );

    let records = service
        .subagent_records(&logical_id(), "0192f0c5-0000-7000-8000-0000000000ff")
        .await
        .expect("the shared facade answers without opening the configured store");
    assert!(records.is_empty(), "the empty shared store has no children");
}

/// Actor 层的 create 身份包含 `instructions`：同一 logical id 换指令是
/// `409 identity_conflict`，`details.field` 指向 `instructions`。
#[tokio::test]
async fn create_identity_includes_instructions_on_the_actor_path() {
    let store = Arc::new(MemorySwarmStore::new());
    let mut row = session_row(Vec::new());
    row.instructions = Some("A".to_owned());
    store.swarm_upsert_session(row).await.expect("seed row");
    let service = AcpSwarmService::new(
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        ActorServiceConfig::cluster_closed(),
    );

    let command = crate::service::CreateSessionCommand {
        logical_id: logical_id(),
        cwd: std::path::PathBuf::from("/tmp"),
        model: None,
        instructions: Some("B".to_owned()),
        mcp_tools: Vec::new(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment: crate::domain::EnvironmentKind::None,
        environment_id: None,
        vault_ids: crate::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    };
    let error = service
        .create_session(command)
        .await
        .expect_err("conflicting instructions");
    assert_eq!(error.code(), ErrorCode::IdentityConflict);
    assert_eq!(error.details()["field"], json!("instructions"));
}
