use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deferred_create_returns_before_the_first_turn_executes() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()),
        service_config(&base_url, &tmp),
    )
    .defer_turn_execution();
    let logical = LogicalId::parse("agent-create-defer").expect("logical id");
    let (_, mut live) = service
        .open_stream(&logical)
        .await
        .expect("pre-subscribe")
        .into_parts();

    let mut command = create_command(&logical, &cwd, Some("hello"));
    command.defer_initial_turn = true;
    let created = service.create_session(command).await.expect("create");
    assert!(created.created);
    assert_eq!(service.deferred_turns(), 1, "the first turn is deferred");
    assert_eq!(
        created.session.state,
        SessionState::Running,
        "acceptance marks the session running before the turn executes"
    );
    assert_eq!(
        created.session.last_item_seq, 1,
        "defer persisted only the user item"
    );
    assert_eq!(stub.main_calls(), 0, "the turn has not run");
    let before = items_of(&service, &logical).await;
    assert_eq!(before.len(), 1, "no assistant item yet");
    assert_eq!(before[0].0, 1, "only the user item is persisted");

    service
        .run_next_turn()
        .await
        .expect("a queued first turn")
        .expect("run the deferred first turn");
    wait_idle(&service, &logical).await;
    assert_eq!(stub.main_calls(), 1, "one turn request after the response");
    let events = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(events.terminal, Some(TurnEvent::Completed { .. })),
        "deferred turn terminal: {:?}",
        events.terminal
    );
    assert!(
        events
            .items
            .iter()
            .any(|item| item.payload["role"] == json!("user")),
        "the persisted user item reaches the stream"
    );
    assert!(
        events.items.iter().any(|item| {
            item.payload["role"] == json!("assistant") && item.payload["complete"] == json!(true)
        }),
        "the assistant completion reaches the stream"
    );
    let reports = service.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "host shutdown report: {:?}",
        reports[0]
    );
}

/// The deferred first turn replays the official frames an SDK sees, in order.
///
/// [`collect_until_terminal`] drops `StreamEvent::Official`; this test keeps
/// them and asserts the SDK-visible sequence of the actor path itself (for the
/// HTTP-level counterpart see `streaming_test`, which drives the fake).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deferred_first_turn_emits_the_official_frames_in_sdk_order() {
    clear_telemetry_env();
    let (base_url, _stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()),
        service_config(&base_url, &tmp),
    )
    .defer_turn_execution();
    let logical = LogicalId::parse("agent-create-official").expect("logical id");
    let (_, mut live) = service
        .open_stream(&logical)
        .await
        .expect("pre-subscribe")
        .into_parts();

    let mut command = create_command(&logical, &cwd, Some("hello"));
    command.defer_initial_turn = true;
    service.create_session(command).await.expect("create");
    service
        .run_next_turn()
        .await
        .expect("a queued first turn")
        .expect("run the deferred first turn");

    // The subscription predates the session row, so it observes the whole
    // first turn; `agent.session.idle` closes it and any other official frame
    // is unexpected.
    let mut official: Vec<OfficialEvent> = Vec::new();
    while !official
        .last()
        .is_some_and(|event| matches!(event, OfficialEvent::SessionIdle { .. }))
    {
        let event = timeout(Duration::from_secs(30), live.recv())
            .await
            .expect("the first turn terminates")
            .expect("the subscription stays live");
        if let StreamEvent::Official(event) = event {
            official.push(event);
        }
    }
    let names: Vec<&str> = official.iter().map(OfficialEvent::event_type).collect();
    assert_eq!(
        names,
        [
            "agent.session.in_progress",
            "agent.session.turn.created",
            "agent.session.turn.in_progress",
            "agent.session.turn.item.added",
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
    );
    let OfficialEvent::TurnCreated { turn_id, turn, .. } = &official[1] else {
        panic!("the first official frame opens the turn: {:?}", official[1]);
    };
    assert!(
        turn.subagent_id.is_none(),
        "a swarm turn belongs to the root agent: {turn:?}"
    );
    let items: Vec<(&str, String)> = official[3..5]
        .iter()
        .map(|event| match event {
            OfficialEvent::TurnItemAdded {
                turn_id: Some(item_turn),
                item,
                ..
            } => {
                assert_eq!(item_turn, turn_id, "the item names the created turn");
                (item.role.as_str(), item.turn_id.clone())
            }
            other => panic!("expected turn.item.added: {other:?}"),
        })
        .collect();
    assert_eq!(
        items,
        vec![("user", turn_id.clone()), ("assistant", turn_id.clone())],
        "the user frame precedes the assistant completion"
    );
    let OfficialEvent::TurnCompleted {
        turn_id: completed_turn,
        ..
    } = &official[11]
    else {
        panic!("the terminal names the turn: {:?}", official[11]);
    };
    assert_eq!(completed_turn, turn_id, "completed closes the created turn");

    // ILOG-6: replay rebuilds the same official frames. Live chunk deltas and
    // the single replay delta deliberately differ in `event_id`, so identity
    // parity excludes only those delta frames.
    let replay = service
        .replay_after(&logical, EventCursor::START)
        .await
        .expect("replay the finished first turn");
    let replayed: Vec<OfficialEvent> = replay
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Official(event) => Some(event),
            _ => None,
        })
        .collect();
    let identities = |events: &[OfficialEvent]| {
        events
            .iter()
            .filter(|event| !matches!(event, OfficialEvent::TurnOutputTextDelta { .. }))
            .map(|event| (event.event_type(), event.event_id().to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        identities(&replayed),
        identities(&official),
        "replay names the same turns and items as the live stream"
    );
    let replay_deltas: Vec<_> = replayed
        .iter()
        .filter_map(|event| match event {
            OfficialEvent::TurnOutputTextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        replay_deltas,
        [format!("{TURN_PREFIX}0").as_str()],
        "replay has no chunk boundaries: one delta carries the full text"
    );

    let reports = service.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "host shutdown report: {:?}",
        reports[0]
    );
}

/// ILOG-2: a finished turn replays exactly the item frames a live subscriber saw.
///
/// The live stream additionally carries custom `turn` frames and seq-less
/// `delta` frames; neither is persisted, so the comparison is over
/// `StreamEvent::Item` and over official `(event_type, event_id)` pairs only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_matches_live_frames() {
    clear_telemetry_env();
    let (base_url, _stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()),
        service_config(&base_url, &tmp),
    )
    .defer_turn_execution();
    let logical = LogicalId::parse("agent-replay-live").expect("logical id");
    let (_, mut live) = service
        .open_stream(&logical)
        .await
        .expect("pre-subscribe")
        .into_parts();

    let mut command = create_command(&logical, &cwd, Some("hello replay"));
    command.defer_initial_turn = true;
    service.create_session(command).await.expect("create");
    service
        .run_next_turn()
        .await
        .expect("a queued first turn")
        .expect("run the deferred first turn");

    let mut live_items = Vec::new();
    let mut live_official = Vec::new();
    let mut live_deltas = 0usize;
    while !live_official
        .last()
        .is_some_and(|event| matches!(event, OfficialEvent::SessionIdle { .. }))
    {
        let event = timeout(Duration::from_secs(30), live.recv())
            .await
            .expect("the first turn terminates")
            .expect("the subscription stays live");
        match event {
            StreamEvent::Item(item) => live_items.push(item),
            StreamEvent::Delta(delta) => {
                assert_eq!(
                    delta.payload["delta"],
                    json!(true),
                    "a live chunk carries the streaming shape: {delta:?}"
                );
                live_deltas += 1;
            }
            StreamEvent::Official(event) => live_official.push(event),
            // Custom turn frames have no persisted counterpart.
            StreamEvent::Turn(_) | StreamEvent::Gap { .. } | StreamEvent::Raw(_) => {}
        }
    }
    assert!(
        live_deltas >= 2,
        "the live stream carried the model chunks: {live_deltas}"
    );
    assert_eq!(
        completed_text(&TurnEvents {
            items: live_items.clone(),
            ..Default::default()
        })
        .first()
        .map(|(_, text)| text.as_str()),
        Some(format!("{TURN_PREFIX}0").as_str()),
        "the live item list ends with the merged answer"
    );

    let replay = service
        .replay_after(&logical, EventCursor::START)
        .await
        .expect("replay the finished turn");
    let replay_items: Vec<_> = replay
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Item(item) => Some(item.clone()),
            _ => None,
        })
        .collect();
    let replay_official: Vec<_> = replay
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Official(event) => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(
        live_items, replay_items,
        "every persisted item frame replays verbatim and in order"
    );
    let identities = |events: &[OfficialEvent]| {
        events
            .iter()
            .filter(|event| !matches!(event, OfficialEvent::TurnOutputTextDelta { .. }))
            .map(|event| (event.event_type(), event.event_id().to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        identities(&live_official),
        identities(&replay_official),
        "the official frames replay with the same ids, in the same order"
    );
    let replay_deltas: Vec<_> = replay_official
        .iter()
        .filter_map(|event| match event {
            OfficialEvent::TurnOutputTextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        replay_deltas,
        [format!("{TURN_PREFIX}0").as_str()],
        "replay sends one full-text delta, not the live chunk boundaries"
    );
}

/// ILOG-3: mid-turn replay exposes no half-written assistant row; after the
/// terminal the same cursor returns the merged row and the terminal exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_mid_turn_gets_final_row_once() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    // Send one chunk, then hold the rest of the answer: the mid-turn replay
    // below runs after a chunk was consumed but before the terminal.
    stub.set_chunk_gap(2_000);
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = Arc::new(
        AcpSwarmService::new(
            Arc::new(MemorySwarmStore::new()),
            service_config(&base_url, &tmp),
        )
        .defer_turn_execution(),
    );
    let logical = LogicalId::parse("agent-reconnect-mid-turn").expect("logical id");

    let mut command = create_command(&logical, &cwd, Some("hello mid turn"));
    command.defer_initial_turn = true;
    service.create_session(command).await.expect("create");
    let admitted = items_of(&service, &logical).await;
    assert_eq!(
        admitted.len(),
        1,
        "only the user item is durable: {admitted:?}"
    );
    let user_seq = admitted[0].0;

    let (_, mut live) = service
        .subscribe(&logical, EventCursor::Tail)
        .await
        .expect("live subscription")
        .into_parts();
    let runner = Arc::clone(&service);
    let turn = tokio::spawn(async move { runner.run_next_turn().await.expect("a queued turn") });
    assert!(
        wait_for_main_calls(&stub, 1, Duration::from_secs(10)).await,
        "the turn reaches the model"
    );
    // Wait until a live chunk was projected and broadcast: this is the event
    // that a per-chunk persistence would have written as a row.
    let delta = timeout(Duration::from_secs(10), async {
        loop {
            match live.recv().await.expect("the live subscription stays open") {
                StreamEvent::Delta(delta) => break delta,
                // The reader may emit unrelated live frames first (turn
                // markers, official frames); keep waiting for the chunk.
                _ => continue,
            }
        }
    })
    .await
    .expect("the first chunk is consumed before the replay");
    assert_eq!(delta.payload["delta"], json!(true));

    // Mid-turn: a cursor after the user item replays no item row at all, so a
    // reconnecting client cannot project a partial assistant message.
    let mid = service
        .replay_after(&logical, EventCursor::after(user_seq))
        .await
        .expect("mid-turn replay");
    assert!(
        mid.iter()
            .all(|event| !matches!(event, StreamEvent::Item(_))),
        "no item row exists before the turn terminal: {mid:?}"
    );

    turn.await
        .expect("the turn task finishes")
        .expect("the deferred turn completes");
    wait_idle(&service, &logical).await;

    let done = service
        .replay_after(&logical, EventCursor::after(user_seq))
        .await
        .expect("post-terminal replay from the same cursor");
    let items: Vec<_> = done
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Item(item) => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(
        items.len(),
        1,
        "the answer is one merged row and appears once: {done:?}"
    );
    assert_eq!(items[0].seq, user_seq + 1, "the row follows the user item");
    assert_eq!(items[0].payload["complete"], json!(true));
    assert_eq!(
        items[0].payload["text"].as_str(),
        Some(format!("{TURN_PREFIX}0").as_str())
    );
    let types: Vec<&str> = done
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(event) => Some(event.event_type()),
            _ => None,
        })
        .collect();
    assert_eq!(
        types
            .iter()
            .filter(|event_type| **event_type == "agent.session.turn.completed")
            .count(),
        1,
        "one terminal per turn: {types:?}"
    );
    assert_eq!(
        types
            .iter()
            .filter(|event_type| **event_type == "agent.session.idle")
            .count(),
        1,
        "one idle frame per turn: {types:?}"
    );
    let seqs: Vec<u64> = done.iter().filter_map(StreamEvent::item_seq).collect();
    assert_eq!(
        seqs,
        vec![items[0].seq],
        "the replay carries no repeated seq: {done:?}"
    );
}
