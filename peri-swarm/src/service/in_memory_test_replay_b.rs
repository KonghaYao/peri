use super::replay_support::*;
use super::*;

#[tokio::test]
async fn replay_session_frames_carry_persisted_metadata_and_prompt_cache() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let mut command = create_command("agent-01", "/tmp");
    command.metadata = UpdateField::Set([("team".to_owned(), "alpha".to_owned())].into());
    command.prompt_cache_options = UpdateField::Set(crate::domain::PromptCacheOptions::new(
        crate::domain::PromptCacheTtl::TwelveHours,
    ));
    service.create_session(command).await.expect("create");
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
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "done", "complete": true}),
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
    let sessions: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::SessionInProgress { session, .. })
            | StreamEvent::Official(OfficialEvent::SessionIdle { session, .. }) => Some(session),
            _ => None,
        })
        .collect();
    assert_eq!(sessions.len(), 2, "in_progress and idle: {backlog:?}");
    for session in sessions {
        assert_eq!(
            session.metadata,
            [("team".to_owned(), "alpha".to_owned())].into(),
            "replay must carry the persisted metadata"
        );
        assert_eq!(
            session.prompt_cache_options,
            Some(crate::domain::PromptCacheOptions::new(
                crate::domain::PromptCacheTtl::TwelveHours
            )),
            "replay must carry the persisted prompt cache options"
        );
    }
}

#[tokio::test]
async fn replay_marks_a_failed_last_turn_failed_after_partial_output() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "hi"}),
    )
    .await;
    // `finish_turn` flushes streamed text before the failure terminal, so a
    // failed turn can still have a persisted final assistant frame.
    append_message(
        &service,
        "agent-01",
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "partial", "complete": true}),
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
            "agent.session.turn.failed",
            "error",
            "agent.session.failed",
        ],
        "a persisted assistant frame must not turn a failed turn into a completion: {ids:?}"
    );
    assert_eq!(ids[10].1, "evt_turn_input_x_failed");
    assert_eq!(ids[11].1, "evt_turn_input_x_error");
    assert_eq!(ids[12].1, "evt_turn_input_x_session_failed");
    let error = backlog
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::Error { error, .. }) => Some(error),
            _ => None,
        })
        .expect("error frame");
    // The turn row is not read during replay: the category is the only code
    // this gateway writes, and the message stays empty instead of invented.
    assert_eq!(error.code, "internal_error");
    assert_eq!(error.kind, "internal_error");
    assert_eq!(error.message, "");
}

#[tokio::test]
async fn replay_from_inside_a_turn_seeds_the_turn_identity() {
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
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "par", "complete": false}),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "partial", "complete": true}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    // The reconnect cursor is the opening item: replay starts after it, so the
    // turn identity comes from the persisted history rather than a new opener.
    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::after(user_seq),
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
    assert_eq!(ids[0].1, "evt_item_itim_msg_1_added");
    assert_eq!(ids[2].1, "evt_item_3_text_delta");
    assert_eq!(ids[5].1, "evt_item_3_done");
    assert_eq!(ids[6].1, "evt_turn_input_x_completed");
    let item = backlog
        .iter()
        .find_map(|event| match event {
            StreamEvent::Item(item) if item.payload["complete"] == json!(true) => Some(item),
            _ => None,
        })
        .expect("the final assistant item");
    assert_eq!(item.seq, 3);
}

#[tokio::test]
async fn replay_leaves_a_live_turn_open() {
    let service = InMemorySwarmService::in_memory(ServiceConfig {
        turn_policy: TurnPolicy::Manual,
        ..ServiceConfig::default()
    });
    seed_session(&service, "agent-01").await;
    submit(&service, "agent-01", "input-1", "hello").await;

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
        ],
        "a still-running turn must not gain a fabricated terminal: {ids:?}"
    );
}

#[tokio::test]
async fn no_cursor_subscription_has_no_backlog() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    submit(&service, "agent-01", "input-1", "hello").await;

    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::Tail,
        )
        .await
        .expect("replay");
    assert!(
        backlog.is_empty(),
        "a subscription without a cursor must start at the tail: {backlog:?}"
    );
}

#[tokio::test]
async fn replay_from_a_steer_keeps_the_opener_turn_id() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "hi"}),
    )
    .await;
    // A delta before the steer proves the turn has no final assistant frame
    // yet, so the live stream would attach the steer to the same turn.
    append_message(
        &service,
        "agent-01",
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "par", "delta": true}),
    )
    .await;
    let steer_seq = append_message(
        &service,
        "agent-01",
        "itim_input_y",
        json!({"role": "user", "text": "adjust"}),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "partial", "complete": true}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    // The reconnect cursor is just before the steer: the window starts with a
    // user item that must not mint `turn_input_y`.
    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::after(steer_seq - 1),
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
    assert_eq!(ids[0].1, "evt_item_3_added");
    assert_eq!(ids[1].1, "evt_item_itim_msg_1_added");
    assert_eq!(
        ids[7].1, "evt_turn_input_x_completed",
        "the steer belongs to the opener's turn: {ids:?}"
    );
    let turn_ids: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemAdded { turn_id, .. }) => turn_id.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(
        turn_ids,
        ["turn_input_x", "turn_input_x"],
        "the steer must keep the live turn id"
    );
}

#[tokio::test]
async fn replay_from_a_tool_only_turn_emits_its_terminal() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "run a tool"}),
    )
    .await;
    let id = LogicalId::parse("agent-01").expect("id");
    for (kind, payload) in [
        (
            ItemKind::ToolCall,
            json!({"toolCallId": "call-1", "name": "read"}),
        ),
        (
            ItemKind::ToolResult,
            json!({"toolCallId": "call-1", "text": "ok"}),
        ),
    ] {
        service
            .append_item_with_id(
                &id,
                kind,
                ItemSource::root(),
                payload,
                Some("itim_tool_1".to_owned()),
            )
            .await
            .expect("append");
    }
    set_state(&service, "agent-01", SessionState::Idle).await;

    // A turn whose only rows are tool frames has no assistant final frame. The
    // lookback still finds its opener, so the window carries a terminal.
    let backlog = service
        .replay_after(&id, EventCursor::after(1))
        .await
        .expect("replay");
    let ids = official_ids(&backlog);
    assert_eq!(
        ids.iter()
            .map(|(kind, _)| kind.as_str())
            .collect::<Vec<_>>(),
        ["agent.session.turn.completed", "agent.session.idle"],
        "{ids:?}"
    );
    assert_eq!(ids[0].1, "evt_turn_input_x_completed");
    assert_eq!(ids[1].1, "evt_turn_input_x_idle");
    let items: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Item(item) => Some(item.seq),
            _ => None,
        })
        .collect();
    assert_eq!(items, [2, 3], "tool rows keep their custom item frames");
}

#[tokio::test]
async fn empty_window_at_the_tail_republishes_the_last_terminal() {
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
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "done", "complete": true}),
    )
    .await;
    set_state(&service, "agent-01", SessionState::Idle).await;

    // `afterSeq` equal to the tail has no rows to replay, but the client may
    // have missed the (unpersisted) terminal. The idle session row proves the
    // last turn closed, so its terminal is republished with the same event ids.
    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::after(2),
        )
        .await
        .expect("replay");
    assert_eq!(
        official_ids(&backlog)
            .iter()
            .map(|(kind, _)| kind.as_str())
            .collect::<Vec<_>>(),
        ["agent.session.turn.completed", "agent.session.idle"]
    );
    assert!(backlog
        .iter()
        .all(|event| !matches!(event, StreamEvent::Item(_))));
}

#[tokio::test]
async fn replay_after_output_starts_a_new_turn_for_the_next_user_item() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    seed_session(&service, "agent-01").await;
    append_message(
        &service,
        "agent-01",
        "itim_input_x",
        json!({"role": "user", "text": "first"}),
    )
    .await;
    append_message(
        &service,
        "agent-01",
        "itim_msg_1",
        json!({"role": "assistant", "messageId": "msg_1", "text": "done", "complete": true}),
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

    // The previous turn already produced its final frame under the replay
    // boundary rule, so the next user item opens a new turn and the window
    // closes it.
    let backlog = service
        .replay_after(
            &LogicalId::parse("agent-01").expect("id"),
            EventCursor::after(2),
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
    assert_eq!(ids[0].1, "evt_turn_input_y_session_in_progress");
    assert_eq!(ids[1].1, "evt_turn_input_y_created");
    assert_eq!(ids[4].1, "evt_turn_input_y_completed");
}
