use super::replay_support::*;
use super::*;

/// A recovered row belongs to no turn, so it is not the first turn row of the
/// replay window: the user item behind it still opens the next turn instead of
/// making replay resend the previous turn's terminal (`first_turn_row_role`).

#[tokio::test]
async fn a_recovered_row_is_not_the_first_turn_row_of_the_window() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "first"}),
    )
    .await;
    let cursor = append_message(
        &service,
        "agent-01",
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "done", "complete": true}),
    )
    .await;
    // Recovery flushed root output after the turn closed: custom item only.
    append_message(
        &service,
        "agent-01",
        "itim_msg_recovered",
        json!({
            "role": "assistant",
            "messageId": "msg_recovered",
            "text": "recovered text",
            "complete": true,
            "recovered": true,
        }),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_input_y",
        json!({"role": "user", "text": "second"}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    // The window is [recovered row, user y]. Its first turn row is the user
    // item and the previous turn already produced output, so the window opens
    // turn y and does not attach itself to turn x.
    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::after(cursor),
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
            "agent.session.turn.completed",
            "agent.session.idle",
        ],
        "{ids:?}"
    );
    assert_eq!(ids[1].1, "evt_turn_input_y_created");
    assert!(
        ids.iter()
            .all(|(_, event_id)| event_id != "evt_turn_input_x_completed"),
        "the recovered row must not replay as turn x's completion: {ids:?}"
    );
}

/// The lookback must not take a recovered row for the completion of the turn
/// before it (`turn_at_cursor`). Without the skip, a cursor after the recovered
/// row closes turn x with it and the next input mints a second turn.
#[tokio::test]
async fn a_recovered_row_after_the_cursor_does_not_close_the_open_turn() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "first"}),
    )
    .await;
    // Turn x produced no final assistant row; recovery then wrote root output
    // that belongs to no turn, and the client reconnects after that row.
    let cursor = append_message(
        &service,
        "agent-01",
        "itim_msg_recovered",
        json!({
            "role": "assistant",
            "messageId": "msg_recovered",
            "text": "recovered text",
            "complete": true,
            "recovered": true,
        }),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_input_y",
        json!({"role": "user", "text": "second"}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::after(cursor),
        )
        .await
        .expect("replay");
    let ids = official_ids(&backlog);
    assert_eq!(
        ids.iter()
            .map(|(kind, _)| kind.as_str())
            .collect::<Vec<_>>(),
        [
            "agent.session.turn.item.added",
            "agent.session.turn.completed",
            "agent.session.idle",
        ],
        "{ids:?}"
    );
    assert_eq!(ids[1].1, "evt_turn_input_x_completed");
}

#[tokio::test]
async fn live_and_replay_agree_on_the_official_type_and_event_id_sequence() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    let id = LogicalId::parse("agent-01").expect("id");
    let subscription = service
        .subscribe(&id, EventCursor::Tail)
        .await
        .expect("subscribe before the turn");

    submit(&service, "agent-01", "input-1", "hello").await;

    let (_, mut live) = subscription.into_parts();
    let mut live_events = Vec::new();
    while let Ok(event) = live.try_recv() {
        live_events.push(event);
    }
    let backlog = service
        .replay_after(&id, EventCursor::START)
        .await
        .expect("replay");
    let live_ids = official_ids(&live_events);
    let replay_ids = official_ids(&backlog);
    assert!(
        live_ids
            .iter()
            .all(|(kind, _)| kind != "agent.session.turn.output_text.delta"),
        "the completion-only fake has no live chunks, so it sends no delta: {live_events:?}"
    );
    let replay_deltas: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnOutputTextDelta {
                delta,
                item_id,
                output_index,
                ..
            }) => Some((delta.clone(), item_id.clone(), *output_index)),
            _ => None,
        })
        .collect();
    let assistant_id = backlog
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. })
                if item.role == "assistant" =>
            {
                Some(item.id.clone())
            }
            _ => None,
        })
        .expect("assistant item");
    assert_eq!(
        replay_deltas,
        [("fake-echo: hello".to_owned(), assistant_id, 0)],
        "replay has no chunk boundaries and sends the full text exactly once"
    );
    let without_delta: Vec<_> = replay_ids
        .into_iter()
        .filter(|(kind, _)| kind != "agent.session.turn.output_text.delta")
        .collect();
    assert_eq!(
        live_ids, without_delta,
        "live and replay keep the same identities outside the replay-only delta: \
         live={live_events:?}"
    );
    assert!(
        live_ids.len() > 5,
        "the parity covers the completion frames, not only the terminal"
    );
}

#[tokio::test]
async fn replay_keeps_the_failure_text_null_because_it_is_not_persisted() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "hi"}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Failed).await;

    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::START,
        )
        .await
        .expect("replay");
    let failed_turn = backlog
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnFailed { turn, .. }) => Some(turn),
            _ => None,
        })
        .expect("turn.failed");
    // The persisted log carries no failure text, so replay keeps it null
    // instead of inventing a reason (the live frame carries the real message).
    assert_eq!(failed_turn.error, None);
}
