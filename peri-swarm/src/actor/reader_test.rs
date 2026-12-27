use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::broadcast;

use super::{ItemLog, PermissionStart, StagedItems, TurnOutcome};
use crate::domain::{
    turn_id_for_item, ApprovalDecision, ItemKind, McpToolSpec, OfficialEvent, PromptCacheOptions,
    PromptCacheTtl, SessionState, StreamEvent, TurnEvent, TurnStatus,
};
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

#[path = "reader_broadcast_test.rs"]
mod broadcast_tests;

#[path = "reader_test_c.rs"]
mod continuation_tests;
#[path = "reader_test_d.rs"]
mod flush_usage_tests;
#[path = "reader_test_a.rs"]
mod live_item_tests;
#[path = "reader_test_b.rs"]
mod steer_terminal_tests;
#[path = "reader_waiting_test.rs"]
mod waiting_tests;

fn session_row() -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: "agent-1".to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-000000000001".to_owned(),
        actor_key: "agent/agent-1".to_owned(),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        environment: crate::domain::EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

struct Fixture {
    log: Arc<ItemLog>,
    store: Arc<dyn SwarmStore>,
    events: broadcast::Receiver<StreamEvent>,
}

async fn fixture() -> Fixture {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row())
        .await
        .expect("session row");
    let (channel, events) = broadcast::channel(64);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));
    Fixture { log, store, events }
}

fn chunk(text: &str) -> serde_json::Value {
    chunk_for("msg-1", text)
}

fn chunk_for(message_id: &str, text: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "messageId": message_id,
            "content": { "type": "text", "text": text },
        },
    })
}

fn thought_for(message_id: &str, text: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": {
            "sessionUpdate": "agent_thought_chunk",
            "messageId": message_id,
            "content": { "type": "text", "text": text },
        },
    })
}

fn child_chunk_for(message_id: &str, text: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "messageId": message_id,
            "content": { "type": "text", "text": text },
        },
        "_meta": { "peri": { "sourceAgentId": "child-1" } },
    })
}

fn tool_call(call_id: &str, input: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": call_id,
            "title": "read",
            "status": "pending",
            "rawInput": { "q": input },
        },
    })
}

fn tool_result(call_id: &str, output: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": call_id,
            "status": "completed",
            "rawOutput": output,
        },
    })
}

fn deltas(events: &[StreamEvent]) -> Vec<crate::domain::ItemDelta> {
    events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Delta(delta) => Some(delta.clone()),
            _ => None,
        })
        .collect()
}

fn items(events: &[StreamEvent]) -> Vec<crate::domain::ItemView> {
    events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Item(item) => Some(item.clone()),
            _ => None,
        })
        .collect()
}

fn official_types(events: &[StreamEvent]) -> Vec<&'static str> {
    events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(official) => Some(official.event_type()),
            _ => None,
        })
        .collect()
}

fn drain(receiver: &mut broadcast::Receiver<StreamEvent>) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        events.push(event);
    }
    events
}

/// ILOG-1: every chunk still reaches a live client, but only the turn terminal
/// writes a row, so one stream is one durable item carrying the full text.
#[tokio::test]
async fn chunks_broadcast_live_and_persist_once() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;

    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest("session/update", &chunk("hel")).await;
    log.ingest("session/update", &chunk("lo")).await;

    let live = drain(&mut events);
    let live_deltas = deltas(&live);
    assert_eq!(
        live_deltas.len(),
        2,
        "every chunk is delivered live: {live:?}"
    );
    assert!(live_deltas
        .iter()
        .all(|delta| delta.item_id == live_deltas[0].item_id));
    assert_eq!(live_deltas[0].payload["role"], "assistant");
    assert_eq!(live_deltas[0].payload["text"], "hel");
    assert_eq!(live_deltas[1].payload["text"], "lo");
    assert!(live_deltas
        .iter()
        .all(|delta| delta.payload["delta"] == json!(true)));
    assert!(
        live.iter().all(|event| event.item_seq().is_none()),
        "a live chunk is not persisted, so it cannot advance the cursor: {live:?}"
    );
    assert_eq!(
        store.swarm_last_seq("agent-1").await.expect("seq"),
        0,
        "no chunk row is written"
    );
    assert!(store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows")
        .is_empty());

    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    let written = items(&seen);
    assert_eq!(written.len(), 1, "one merged row per stream per turn");
    assert_eq!(written[0].payload["role"], "assistant");
    assert_eq!(written[0].payload["text"], "hello");
    assert_eq!(written[0].payload["complete"], true);
    assert_eq!(written[0].seq, 1);
    assert_eq!(
        written[0].item_id, live_deltas[0].item_id,
        "live deltas and the merged row share one item identity"
    );

    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1, "exactly one stored row: {rows:?}");
    assert_eq!(rows[0].payload["text"], json!("hello"));
    assert_eq!(rows[0].payload["complete"], json!(true));
    assert!(rows[0].payload.get("delta").is_none());
    assert_eq!(store.swarm_last_seq("agent-1").await.expect("seq"), 1);

    // Ordering contract: the completion item is persisted before the turn
    // terminal is announced. The official terminal frames follow it.
    let terminal = seen
        .iter()
        .position(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. })))
        .expect("turn completed");
    assert_eq!(terminal, seen.len() - 3);
    assert!(matches!(
        &seen[terminal + 1],
        StreamEvent::Official(event) if event.event_type() == "agent.session.turn.completed"
    ));
    assert!(matches!(
        &seen[terminal + 2],
        StreamEvent::Official(event) if event.event_type() == "agent.session.idle"
    ));

    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
    assert_eq!(row.last_item_seq, 1);
}

#[tokio::test]
async fn a_batched_burst_keeps_host_order_and_consecutive_seqs() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;

    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    log.ingest_batch(vec![
        ("session/update".to_owned(), tool_call("call-1", "read a")),
        ("session/update".to_owned(), chunk("he")),
        ("session/update".to_owned(), chunk("llo")),
        ("session/update".to_owned(), tool_result("call-1", "done")),
    ])
    .await;

    let seen = drain(&mut events);
    let written = items(&seen);
    assert_eq!(
        written.len(),
        2,
        "tool frames are one row each and chunks produce no row: {seen:?}"
    );
    assert_eq!(written[0].seq + 1, written[1].seq, "the run is contiguous");
    assert_eq!(written[0].kind, ItemKind::ToolCall);
    assert_eq!(written[1].kind, ItemKind::ToolResult);
    assert_eq!(
        store.swarm_last_seq("agent-1").await.expect("seq"),
        2,
        "only durable items consume seqs"
    );
    // The chunks between the tool rows are still delivered, in host order.
    let live_deltas = deltas(&seen);
    assert_eq!(live_deltas.len(), 2);
    let kinds: Vec<&str> = seen
        .iter()
        .filter(|event| !matches!(event, StreamEvent::Official(_)))
        .map(|event| match event {
            StreamEvent::Item(_) => "item",
            StreamEvent::Delta(_) => "delta",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["item", "delta", "delta", "item"], "{seen:?}");

    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Running);
    assert_eq!(row.last_item_seq, 2, "the cursor moves with the batch");

    // The turn's completion still flushes the whole streamed text under the
    // stable identity, as the next item.
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let completion = items(&drain(&mut events))
        .into_iter()
        .find(|item| item.payload["complete"] == true)
        .expect("completion item");
    assert_eq!(completion.item_id, live_deltas[0].item_id);
    assert_eq!(completion.payload["text"], "hello");
    assert_eq!(completion.seq, 3);
}

#[tokio::test]
async fn user_input_is_one_frame_with_a_stable_identity_and_advances_the_tail() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;

    let input_id = "0192f0c5-0000-7000-8000-00000000abcd";
    let (seq, item_id) = log
        .record_user_input(Some(input_id), "hello")
        .await
        .expect("user item");
    assert_eq!(seq, 1);
    assert_eq!(item_id, format!("itim_input_{input_id}"));

    let seen = drain(&mut events);
    assert_eq!(seen.len(), 1, "the user message is a single frame");
    let StreamEvent::Item(item) = &seen[0] else {
        panic!("expected the user item, got {:?}", seen[0]);
    };
    assert_eq!(item.kind, ItemKind::Message);
    assert_eq!(item.seq, 1);
    assert_eq!(item.item_id, format!("itim_input_{input_id}"));
    assert_eq!(item.id, item.item_id);
    assert_eq!(item.source.agent_id, "root");
    assert_eq!(item.payload["role"], json!("user"));
    assert_eq!(item.payload["text"], json!("hello"));
    assert_eq!(item.payload["inputId"], json!(input_id));
    assert!(
        item.payload.get("complete").is_none(),
        "a user frame must not terminate an assistant replay: {:?}",
        item.payload
    );
    assert_eq!(
        log.tail().load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the shared tail tracks the appended seq"
    );

    // The host's `user_message_chunk` echo is dropped by the projection, so a
    // turn must not mint a second user row. The turn id is the one derived from
    // the accepted user item.
    let turn_id = turn_id_for_item(&item_id);
    log.begin_turn("req-user", &turn_id).await.expect("turn");
    log.ingest(
        "session/update",
        &json!({
            "update": {
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "hello" },
            },
        }),
    )
    .await;
    log.finish_turn("req-user", TurnOutcome::Completed("end_turn".into()))
        .await;
    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("items");
    assert_eq!(rows.len(), 1, "no duplicate user frame: {rows:?}");
}

#[tokio::test]
async fn terminal_for_another_turn_is_ignored() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;

    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.finish_turn("req-2", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))),
        "a stale terminal must not close the active turn"
    );
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Running);
}

#[tokio::test]
async fn idle_error_fails_only_its_matching_turn() {
    let Fixture { log, store, .. } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    let mut failed = run_terminal("req-old", "error");
    failed["update"]["error"] = json!({"code":-32603, "message":"Peri execution failed"});
    log.ingest("session/update", &failed).await;
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    failed["_meta"]["peri.requestId"] = json!("req-1");
    log.ingest("session/update", &failed).await;
    let row = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, crate::domain::TurnStatus::Failed);
    assert_eq!(row.error.unwrap()["message"], "Peri execution failed");
}

#[tokio::test]
async fn cancelled_running_turn_replays_its_terminal_before_the_next_turn() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    for (input, reason) in [("first", "cancelled"), ("second", "end_turn")] {
        let (_, item) = log.record_user_input(Some(input), input).await.unwrap();
        log.begin_turn(input, &turn_id_for_item(&item))
            .await
            .unwrap();
        log.finish_turn(input, TurnOutcome::Completed(reason.into()))
            .await;
    }
    let session = store.swarm_get_session("agent-1").await.unwrap().unwrap();
    let replay = crate::service::replay_backlog(
        store.as_ref(),
        &session,
        crate::domain::EventCursor::START,
        false,
    )
    .await
    .unwrap();
    let terminals = |frames: Vec<StreamEvent>| {
        frames
            .into_iter()
            .filter_map(|frame| match frame {
                StreamEvent::Official(
                    event @ (OfficialEvent::TurnCompleted { .. }
                    | OfficialEvent::TurnCancelled { .. }
                    | OfficialEvent::TurnFailed { .. }),
                ) => Some(event),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let live = terminals(drain(&mut events));
    assert_eq!(terminals(replay), live);
    assert!(matches!(live.as_slice(), [
        OfficialEvent::TurnCancelled { turn, .. },
        OfficialEvent::TurnCompleted { .. },
    ] if turn.id == "turn_input_first" && turn.started_at.is_some()));
}

#[tokio::test]
async fn idle_state_update_terminal_is_the_active_turn() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest("session/update", &run_terminal("req-1", "cancelled"))
        .await;

    let seen = drain(&mut events);
    assert!(seen.iter().any(|event| matches!(
        event,
        StreamEvent::Turn(TurnEvent::Completed { stop_reason, .. }) if stop_reason == "cancelled"
    )));
    assert!(log.active_turn().is_none());

    // The ACP stop reason and the SDK event type describe the same outcome.
    assert!(seen.iter().any(|event| matches!(
        event,
        StreamEvent::Official(crate::domain::OfficialEvent::TurnCancelled { turn, .. })
            if turn.status == "cancelled"
    )));
    assert!(!official_types(&seen).contains(&"agent.session.turn.completed"));
    let row = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read turn")
        .expect("turn row");
    assert_eq!(row.status, crate::domain::TurnStatus::Cancelled);
    assert!(row.completed_at.is_some());

    // `turns.list`/`turns.retrieve` read the same row, so both report the
    // official status instead of `completed`.
    let page = crate::service::list_turns_from_store(
        store.as_ref(),
        "agent-1",
        &crate::domain::TurnsWindow {
            order: crate::domain::ItemOrder::Desc,
            after: None,
            limit: 10,
        },
    )
    .await
    .expect("turns.list");
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data[0].status, "cancelled");
    let retrieved = crate::service::get_turn_from_store(store.as_ref(), "agent-1", "turn_1")
        .await
        .expect("turns.retrieve");
    assert_eq!(retrieved.status, "cancelled");
}

#[tokio::test]
async fn idle_frame_carries_the_persisted_metadata_and_prompt_cache_options() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    let mut row = session_row();
    row.metadata = [("team".to_owned(), "alpha".to_owned())].into();
    row.prompt_cache_options = Some(PromptCacheOptions::new(PromptCacheTtl::TwelveHours));
    store.swarm_upsert_session(row).await.expect("session row");

    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    let idle = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::SessionIdle { session, .. }) => Some(session),
            _ => None,
        })
        .expect("agent.session.idle");
    assert_eq!(
        idle.metadata,
        [("team".to_owned(), "alpha".to_owned())].into()
    );
    assert_eq!(
        idle.prompt_cache_options,
        Some(PromptCacheOptions::new(PromptCacheTtl::TwelveHours))
    );
}

#[tokio::test]
async fn open_turn_is_visible_to_close_waiters() {
    let Fixture { log, .. } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    // After a steer hands the turn to a queued run, the prompt caller waits for
    // that run to close the turn. A waiter that reads the open turn as already
    // closed closes it with the attempt's `cancelled` terminal instead.
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(200),
            log.wait_turn_closed("req-1", std::time::Duration::from_secs(30)),
        )
        .await
        .is_err(),
        "an open turn must keep close waiters blocked"
    );
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    assert!(
        log.wait_turn_closed("req-1", std::time::Duration::from_secs(1))
            .await
    );
}

#[tokio::test]
async fn replay_frames_are_not_persisted() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest(
        "session/update",
        &json!({
            "sessionId": "agent-1",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": "msg-old",
                "content": { "type": "text", "text": "history" },
                "_meta": { "periReplay": true },
            },
        }),
    )
    .await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, StreamEvent::Item(_))),
        "replayed history must not become Swarm items"
    );
    assert_eq!(store.swarm_last_seq("agent-1").await.expect("seq"), 0);
}

#[tokio::test]
async fn child_receipts_keep_their_own_source_and_identity() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest(
        "peri/agent_event",
        &json!({
            "sessionId": "agent-1",
            "event": {
                "type": "subagent_stopped",
                "value": {
                    "agent_name": "explorer",
                    "result": "done",
                    "is_error": false,
                    "instance_id": "child-1",
                },
            },
        }),
    )
    .await;

    let seen = drain(&mut events);
    let item = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Item(item) if item.kind == ItemKind::Receipt => Some(item),
            _ => None,
        })
        .expect("receipt item");
    assert_eq!(item.source.agent_id, "child:child-1");
}

#[tokio::test]
async fn thought_streams_flush_as_thoughts() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest(
        "session/update",
        &json!({
            "sessionId": "agent-1",
            "update": {
                "sessionUpdate": "agent_thought_chunk",
                "messageId": "msg-t",
                "content": { "type": "text", "text": "why" },
            },
        }),
    )
    .await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    let written = items(&seen);
    assert_eq!(written.len(), 1, "one row for the thought stream");
    assert_eq!(written[0].kind, ItemKind::Thought);
    assert_eq!(written[0].payload["text"], "why");
    assert_eq!(written[0].payload["complete"], true);
    assert_eq!(deltas(&seen).len(), 1, "the chunk still streams live");
    assert_eq!(deltas(&seen)[0].kind, ItemKind::Thought);
}

#[tokio::test]
async fn live_failed_turn_carries_the_failure_text() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.finish_turn(
        "req-1",
        TurnOutcome::Failed {
            code: -32603,
            message: "model refused".to_owned(),
        },
    )
    .await;

    let seen = drain(&mut events);
    let failed_turn = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(crate::domain::OfficialEvent::TurnFailed { turn, .. }) => {
                Some(turn)
            }
            _ => None,
        })
        .expect("turn.failed frame");
    assert_eq!(
        failed_turn.error,
        Some(json!({ "code": "internal_error", "message": "model refused" }))
    );
    let failed_session = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(crate::domain::OfficialEvent::SessionFailed {
                session, ..
            }) => Some(session),
            _ => None,
        })
        .expect("session.failed frame");
    assert_eq!(failed_session.error.as_deref(), Some("model refused"));
}

#[tokio::test]
async fn steer_user_frame_keeps_the_open_turn_id() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_input_x").await.expect("turn");
    drain(&mut events);

    // A user input accepted while the turn is open is a steer: the live frame
    // must name the open turn, which is exactly the turn id replay recovers
    // from the opener before the cursor.
    log.record_user_input(Some("steer-1"), "adjust")
        .await
        .expect("steer item");

    let seen = drain(&mut events);
    let added: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(crate::domain::OfficialEvent::TurnItemAdded {
                turn_id,
                item,
                ..
            }) => Some((turn_id.clone(), item.role.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        added,
        [(Some("turn_input_x".to_owned()), "user".to_owned())],
        "a steer keeps the live turn id: {seen:?}"
    );
    assert!(
        !seen.iter().any(|event| matches!(
            event,
            StreamEvent::Official(crate::domain::OfficialEvent::TurnCreated { .. })
        )),
        "a steer does not open a second turn"
    );
}

#[tokio::test]
async fn turn_start_announces_progress_before_the_user_item() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    let (_, item_id) = log
        .record_user_input(Some("input-1"), "hello")
        .await
        .expect("user item");
    let turn_id = turn_id_for_item(&item_id);
    log.begin_turn("req-1", &turn_id).await.expect("turn");

    let seen = drain(&mut events);
    assert_eq!(
        official_types(&seen),
        [
            "agent.session.in_progress",
            "agent.session.turn.created",
            "agent.session.turn.in_progress",
            "agent.session.turn.item.added",
        ],
        "{seen:?}"
    );
    let ids: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(official) => Some(official.event_id()),
            _ => None,
        })
        .collect();
    assert_eq!(
        ids,
        [
            format!("evt_{turn_id}_session_in_progress"),
            format!("evt_{turn_id}_created"),
            format!("evt_{turn_id}_in_progress"),
            "evt_item_1_added".to_owned(),
        ]
    );
    // The custom frames keep their meaning: the accepted item, then the turn.
    assert!(matches!(&seen[0], StreamEvent::Item(_)));
    assert!(matches!(
        seen.last(),
        Some(StreamEvent::Turn(TurnEvent::Started { .. }))
    ));
}

#[tokio::test]
async fn assistant_completion_reports_item_parts_and_final_phase() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    log.ingest("session/update", &chunk("hel")).await;
    log.ingest("session/update", &chunk("lo")).await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    assert_eq!(
        official_types(&seen),
        [
            "agent.session.turn.item.added",
            "agent.session.turn.content_part.added",
            "agent.session.turn.output_text.delta",
            "agent.session.turn.output_text.delta",
            "agent.session.turn.output_text.done",
            "agent.session.turn.content_part.done",
            "agent.session.turn.item.done",
            "agent.session.turn.completed",
            "agent.session.idle",
        ],
        "{seen:?}"
    );
    let (completion_seq, completion_id) = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Item(item) if item.payload["complete"] == json!(true) => {
                Some((item.seq, item.item_id.clone()))
            }
            _ => None,
        })
        .expect("completion item");
    let done = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemDone {
                output_index, item, ..
            }) => Some((*output_index, item)),
            _ => None,
        })
        .expect("item.done");
    assert_eq!(done.0, 0);
    assert_eq!(done.1.status, "completed");
    assert_eq!(done.1.phase.as_deref(), Some("final_answer"));
    assert_eq!(done.1.turn_id, "turn_1");
    assert_eq!(
        done.1.content,
        [crate::domain::OfficialContent::OutputText {
            text: "hello".to_owned(),
        }]
    );

    let ids: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(official)
                if official.event_type() != "agent.session.turn.completed"
                    && official.event_type() != "agent.session.idle" =>
            {
                Some(official.event_id())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        ids,
        [
            format!("evt_item_{completion_id}_added"),
            format!("evt_item_{completion_id}_part_added"),
            format!("evt_item_{completion_id}_delta_1"),
            format!("evt_item_{completion_id}_delta_2"),
            format!("evt_item_{completion_seq}_text_done"),
            format!("evt_item_{completion_seq}_part_done"),
            format!("evt_item_{completion_seq}_done"),
        ]
    );
}

/// The queued-run start that adopts `request_id` as the open turn's
/// continuation.
fn queued_run_started(request_id: &str) -> serde_json::Value {
    json!({
        "sessionId":"agent-1", "update":{"sessionUpdate":"state_update","state":"running"},
        "_meta":{"peri.requestId":request_id,"peri.generation":"gen-1","peri.runKind":"queued"}
    })
}

/// An idle state update for a run (or the prompt attempt) of the open turn.
fn run_terminal(request_id: &str, stop_reason: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": {"sessionUpdate": "state_update", "state": "idle", "stopReason": stop_reason},
        "_meta": {"peri.requestId": request_id}
    })
}
