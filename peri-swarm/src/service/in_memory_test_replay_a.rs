use super::replay_support::*;
use super::*;

#[tokio::test]
async fn truncated_opener_replays_the_reply_and_terminal_without_inventing_input_text() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    let id = LogicalId::parse("agent-01").expect("id");
    let opener = append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({
            "role":"user",
            "inputId":"x",
            "text":"x".repeat(crate::domain::item::MAX_PAYLOAD_BYTES),
        }),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_answer",
        json!({"role":"assistant","text":"final","complete":true}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    for cursor in [EventCursor::START, EventCursor::after(opener)] {
        let replay = service.replay_after(&id, cursor).await.expect("replay");
        let added: Vec<_> = replay
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. }) => Some(item),
                _ => None,
            })
            .collect();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].turn_id, "turn_input_x");
        assert_eq!(added[0].role, "assistant");
        assert!(official_ids(&replay)
            .iter()
            .any(|(_, id)| id == "evt_turn_input_x_completed"));
    }
}

#[tokio::test]
async fn replay_keeps_every_assistant_message_of_one_turn() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "hi"}),
    )
    .await;
    // A turn can persist several final assistant messages (e.g. across tool
    // calls); the first one must not close the turn.
    append_message(
        &service,
        "agent-01",
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "first", "complete": true}),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_msg_2",
        json!({"role": "assistant", "messageId": "msg_2", "text": "second", "complete": true}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::START,
        )
        .await
        .expect("replay");
    let ids = official_ids(&backlog);
    assert_eq!(
        ids.iter()
            .map(|(kind, _)| kind.as_str())
            .collect::<Vec<_>>(),
        [
            "agent.session.in_progress",
            "agent.session.turn.created",
            "agent.session.turn.in_progress",
            "agent.session.turn.item.added",
            "agent.session.turn.item.added",
            "agent.session.turn.content_part.added",
            "agent.session.turn.output_text.delta",
            "agent.session.turn.output_text.done",
            "agent.session.turn.content_part.done",
            "agent.session.turn.item.done",
            "agent.session.turn.item.added",
            "agent.session.turn.content_part.added",
            "agent.session.turn.output_text.delta",
            "agent.session.turn.output_text.done",
            "agent.session.turn.content_part.done",
            "agent.session.turn.item.done",
            "agent.session.turn.completed",
            "agent.session.idle",
        ],
        "{ids:?}"
    );
    let turn_id = "turn_input_x";
    assert_eq!(ids[0].1, "evt_turn_input_x_session_in_progress");
    assert_eq!(ids[1].1, "evt_turn_input_x_created");
    assert_eq!(ids[2].1, "evt_turn_input_x_in_progress");
    assert_eq!(ids[3].1, "evt_item_1_added");
    assert_eq!(ids[4].1, "evt_item_itim_msg_1_added");
    assert_eq!(ids[6].1, "evt_item_2_text_delta");
    assert_eq!(ids[9].1, "evt_item_2_done");
    assert_eq!(ids[10].1, "evt_item_itim_msg_2_added");
    assert_eq!(ids[12].1, "evt_item_3_text_delta");
    assert_eq!(ids[15].1, "evt_item_3_done");
    assert_eq!(ids[16].1, "evt_turn_input_x_completed");
    assert_eq!(ids[17].1, "evt_turn_input_x_idle");
    let added: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. }) => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(added.len(), 3);
    assert!(added.iter().all(|item| item.turn_id == turn_id));
    // Old rows carry no phase/outputIndex: replay keeps the legacy default and
    // numbers the completed messages in row order.
    let done: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemDone {
                output_index, item, ..
            }) => Some((*output_index, item.phase.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        done,
        [
            (0, Some("final_answer".to_owned())),
            (1, Some("final_answer".to_owned())),
        ],
        "legacy payloads replay as final answers with sequential indices"
    );
}

#[tokio::test]
async fn replay_emits_one_full_text_delta_per_assistant_item() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    let user_seq = append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "hi"}),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_msg_full",
        json!({
            "role": "assistant",
            "messageId": "msg_full",
            "text": "full answer",
            "complete": true
        }),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    let assert_window = |backlog: &[StreamEvent], label: &str| {
        let assistant = backlog
            .iter()
            .find_map(|event| match event {
                StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. })
                    if item.role == "assistant" =>
                {
                    Some(item.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label}: assistant item: {backlog:?}"));
        let frames: Vec<&OfficialEvent> = backlog
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Official(event) => match event {
                    OfficialEvent::TurnItemAdded { item, .. } if item.id == assistant.id => {
                        Some(event)
                    }
                    OfficialEvent::TurnContentPartAdded { item_id, .. }
                    | OfficialEvent::TurnOutputTextDelta { item_id, .. }
                    | OfficialEvent::TurnOutputTextDone { item_id, .. }
                    | OfficialEvent::TurnContentPartDone { item_id, .. }
                        if item_id == &assistant.id =>
                    {
                        Some(event)
                    }
                    OfficialEvent::TurnItemDone { item, .. } if item.id == assistant.id => {
                        Some(event)
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            frames
                .iter()
                .map(|event| event.event_type())
                .collect::<Vec<_>>(),
            [
                "agent.session.turn.item.added",
                "agent.session.turn.content_part.added",
                "agent.session.turn.output_text.delta",
                "agent.session.turn.output_text.done",
                "agent.session.turn.content_part.done",
                "agent.session.turn.item.done",
            ],
            "{label}: added -> delta -> done, no special mid-item frames: {backlog:?}"
        );
        let deltas: Vec<&OfficialEvent> = frames
            .iter()
            .copied()
            .filter(|event| matches!(event, OfficialEvent::TurnOutputTextDelta { .. }))
            .collect();
        assert_eq!(deltas.len(), 1, "{label}: exactly one delta: {backlog:?}");
        let OfficialEvent::TurnOutputTextDelta {
            event_id,
            session_id,
            turn_id,
            item_id,
            content_index,
            output_index,
            delta,
            ..
        } = deltas[0]
        else {
            unreachable!("filtered to one delta");
        };
        assert_eq!(event_id, "evt_item_2_text_delta");
        assert_eq!(session_id, "agent-01");
        assert_eq!(turn_id.as_deref(), Some("turn_input_x"));
        assert_eq!(item_id, &assistant.id);
        assert_eq!(*content_index, 0);
        assert_eq!(*output_index, 0);
        assert_eq!(
            delta.as_str(),
            "full answer",
            "{label}: the whole text once"
        );
        assert_eq!(
            frames
                .iter()
                .filter(|event| matches!(event, OfficialEvent::TurnItemAdded { .. }))
                .count(),
            1,
            "{label}: no repeated item.added: {backlog:?}"
        );
    };

    let full = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::START,
        )
        .await
        .expect("afterSeq=0");
    assert_window(&full, "afterSeq=0");

    let middle = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::after(user_seq),
        )
        .await
        .expect("mid-turn cursor");
    assert_window(&middle, "mid-turn");
    assert!(
        !middle.iter().any(|event| matches!(
            event,
            StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. })
                if item.role == "user"
        )),
        "the window starts inside the turn: {middle:?}"
    );
}

#[tokio::test]
async fn replay_reads_the_persisted_phase_and_output_index() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "hi"}),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_msg_b",
        json!({
            "role": "assistant",
            "messageId": "msg_b",
            "text": "working",
            "complete": true,
            "phase": "commentary",
            "outputIndex": 0,
        }),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_msg_a",
        json!({
            "role": "assistant",
            "messageId": "msg_a",
            "text": "answer",
            "complete": true,
            "phase": "final_answer",
            "outputIndex": 1,
        }),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::START,
        )
        .await
        .expect("replay");
    let done: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemDone {
                output_index, item, ..
            }) => Some((*output_index, item.phase.clone(), item.id.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        done,
        [
            (0, Some("commentary".to_owned()), "itim_msg_b".to_owned()),
            (1, Some("final_answer".to_owned()), "itim_msg_a".to_owned()),
        ],
        "replay must read the persisted facts, not re-derive them"
    );
}

#[tokio::test]
async fn replay_ignores_child_messages_for_official_items_and_output_index() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "hi"}),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_msg_root",
        json!({
            "role": "assistant",
            "messageId": "msg_root",
            "text": "root answer",
            "complete": true,
            "phase": "final_answer",
            "outputIndex": 0,
        }),
    )
    .await;
    // A child completion is a persisted row but not a root output: replay must
    // not turn it into an official item or let it claim the final phase.
    append_message_from(
        &service,
        "agent-01",
        "itim_msg_child",
        ItemSource {
            agent_id: "child:child-1".to_owned(),
            task_id: None,
        },
        json!({
            "role": "assistant",
            "messageId": "msg_child",
            "text": "child answer",
            "complete": true,
        }),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::START,
        )
        .await
        .expect("replay");
    let done: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemDone {
                output_index, item, ..
            }) => Some((*output_index, item.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(done.len(), 1, "{backlog:?}");
    assert_eq!(done[0].0, 0, "the child row must not consume output 0");
    assert_eq!(done[0].1.id, "itim_msg_root");
    assert_eq!(done[0].1.phase.as_deref(), Some("final_answer"));
    assert!(
        !backlog.iter().any(|event| matches!(
            event,
            StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. })
                if item.id == "itim_msg_child"
        )),
        "child rows must not produce official item.added"
    );
    // The custom item surface still carries the child row.
    assert!(backlog.iter().any(|event| matches!(
        event,
        StreamEvent::Item(item) if item.item_id == "itim_msg_child"
    )));
}

#[tokio::test]
async fn replay_lookback_ignores_child_output_when_deciding_steer() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "hi"}),
    )
    .await;
    let child_seq = append_message_from(
        &service,
        "agent-01",
        "itim_msg_child",
        ItemSource {
            agent_id: "child:child-1".to_owned(),
            task_id: None,
        },
        json!({
            "role": "assistant",
            "messageId": "msg_child",
            "text": "child answer",
            "complete": true,
        }),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_input_y",
        json!({"role": "user", "text": "adjust"}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    // Child output must not close the root turn. The window starts at the
    // second user item; the lookback must still attach it to `turn_input_x`.
    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::after(child_seq),
        )
        .await
        .expect("replay");
    let steer = backlog
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemAdded { turn_id, item, .. })
                if item.role == "user" =>
            {
                Some(turn_id.clone())
            }
            _ => None,
        })
        .expect("user item added");
    assert_eq!(
        steer,
        Some("turn_input_x".to_owned()),
        "child output must not make the next user item a new turn: {backlog:?}"
    );
}

/// A user item that opens a turn, as the fake would broadcast it.
fn opening_user_item(item_id: &str) -> ItemView {
    ItemView {
        id: item_id.to_owned(),
        seq: 1,
        item_id: item_id.to_owned(),
        kind: ItemKind::Message,
        source: ItemSource::root(),
        payload: json!({"role": "user", "text": "hi"}),
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        truncated: false,
    }
}

fn collected_live_events(subscription: EventSubscription) -> Vec<StreamEvent> {
    let (_, mut live) = subscription.into_parts();
    let mut events = Vec::new();
    while let Ok(event) = live.try_recv() {
        events.push(event);
    }
    events
}

fn assert_only_the_session_frame_is_missing(events: &[StreamEvent]) {
    let ids = official_ids(events);
    assert!(
        ids.iter()
            .all(|(kind, _)| kind != "agent.session.in_progress"),
        "an unreadable row must not produce a fabricated session snapshot: {ids:?}"
    );
    for expected in [
        "agent.session.turn.created",
        "agent.session.turn.in_progress",
        "agent.session.turn.item.added",
    ] {
        assert!(
            ids.iter().any(|(kind, _)| kind == expected),
            "{expected} must survive the missing session snapshot: {ids:?}"
        );
    }
}

#[tokio::test]
async fn unreadable_session_row_skips_only_the_in_progress_frame() {
    let store = Arc::new(MemorySwarmStore::new());
    let service = InMemorySwarmService::new(store.clone(), ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    let id = LogicalId::parse("agent-01").expect("id");
    let subscription = service.open_stream(&id).await.expect("open stream");

    store.fail_session_reads_after(0);
    service
        .broadcast_official_item(&id, &opening_user_item("itim_input_unreadable"))
        .await;

    assert_only_the_session_frame_is_missing(&collected_live_events(subscription));
}

#[tokio::test]
async fn deleted_session_row_skips_only_the_in_progress_frame() {
    let store = Arc::new(MemorySwarmStore::new());
    let service = InMemorySwarmService::new(store.clone(), ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    let id = LogicalId::parse("agent-01").expect("id");
    let subscription = service.open_stream(&id).await.expect("open stream");

    store
        .swarm_delete_session("agent-01")
        .await
        .expect("delete the row behind the stream");
    service
        .broadcast_official_item(&id, &opening_user_item("itim_input_deleted"))
        .await;

    assert_only_the_session_frame_is_missing(&collected_live_events(subscription));
}
