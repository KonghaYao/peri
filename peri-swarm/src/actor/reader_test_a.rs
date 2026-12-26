//! Live official item and delta delivery tests.
//!
//! Child module of `reader_test.rs`; shares its fixtures and imports.

use super::*;

#[tokio::test]
async fn live_chunks_emit_one_official_item_and_three_deltas() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    let chunks = ["one", "two", "three"];
    for text in chunks {
        log.ingest("session/update", &chunk(text)).await;
    }
    let live = drain(&mut events);
    let added: Vec<_> = live
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. })
                if item.role == "assistant" =>
            {
                Some(item.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(added.len(), 1, "one item introduction: {live:?}");
    let item_id = added[0].id.clone();
    let deltas: Vec<_> = live
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(event @ OfficialEvent::TurnOutputTextDelta { .. }) => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(deltas.len(), 3, "one official delta per chunk: {live:?}");
    for (index, event) in deltas.iter().enumerate() {
        let OfficialEvent::TurnOutputTextDelta {
            event_id,
            session_id,
            turn_id,
            item_id: delta_item,
            content_index,
            output_index,
            delta,
            ..
        } = event
        else {
            unreachable!("filtered to deltas");
        };
        assert_eq!(delta_item, &item_id);
        assert_eq!(session_id, "agent-1");
        assert_eq!(turn_id.as_deref(), Some("turn_1"));
        assert_eq!(*content_index, 0);
        assert_eq!(*output_index, 0);
        assert_eq!(delta.as_str(), chunks[index]);
        assert_eq!(
            event_id,
            &format!("evt_item_{item_id}_delta_{}", index + 1),
            "live ids are deterministic per in-process chunk"
        );
    }
    let part_added: Vec<_> = live
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(event @ OfficialEvent::TurnContentPartAdded { .. }) => {
                Some(event)
            }
            _ => None,
        })
        .collect();
    assert_eq!(part_added.len(), 1, "the part is added once: {live:?}");
    let OfficialEvent::TurnContentPartAdded { output_index, .. } = part_added[0] else {
        unreachable!("filtered to parts");
    };
    assert_eq!(*output_index, 0);
    assert_eq!(
        official_types(&live),
        [
            "agent.session.turn.item.added",
            "agent.session.turn.content_part.added",
            "agent.session.turn.output_text.delta",
            "agent.session.turn.output_text.delta",
            "agent.session.turn.output_text.delta",
        ],
        "the first chunk introduces the item and part; later chunks are deltas only: {live:?}"
    );
    let position =
        |predicate: &dyn Fn(&StreamEvent) -> bool| live.iter().position(predicate).expect("frame");
    let added_at = position(&|event| {
        matches!(
            event,
            StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. })
                if item.role == "assistant"
        )
    });
    let part_at = position(&|event| {
        matches!(
            event,
            StreamEvent::Official(OfficialEvent::TurnContentPartAdded { .. })
        )
    });
    let first_delta_at = position(&|event| {
        matches!(
            event,
            StreamEvent::Official(OfficialEvent::TurnOutputTextDelta { .. })
        )
    });
    assert!(added_at < part_at && part_at < first_delta_at, "{live:?}");

    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let completion = drain(&mut events);
    assert_eq!(
        official_types(&completion),
        [
            "agent.session.turn.output_text.done",
            "agent.session.turn.content_part.done",
            "agent.session.turn.item.done",
            "agent.session.turn.completed",
            "agent.session.idle",
        ],
        "a live-chunked item is only closed at the terminal: {completion:?}"
    );
    assert!(
        !completion.iter().any(|event| matches!(
            event,
            StreamEvent::Official(OfficialEvent::TurnItemAdded { .. })
        )),
        "the terminal must not repeat item.added: {completion:?}"
    );
    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(
        rows.len(),
        1,
        "three chunks still merge into one row: {rows:?}"
    );
    assert_eq!(rows[0].kind, ItemKind::Message);
    assert_eq!(rows[0].payload["text"], json!("onetwothree"));
    assert_eq!(rows[0].payload["complete"], json!(true));
    assert_eq!(rows[0].payload["outputIndex"], json!(0));
    assert!(
        rows.iter().all(|row| row.payload.get("delta").is_none()),
        "no chunk row is persisted: {rows:?}"
    );
    let done = completion
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemDone {
                output_index, item, ..
            }) => Some((*output_index, item)),
            _ => None,
        })
        .expect("item.done");
    assert_eq!(done.0, 0, "done reuses the live output index");
    assert_eq!(done.1.id, item_id);
}

#[tokio::test]
async fn live_deltas_do_not_change_a_cancelled_terminal() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    log.ingest("session/update", &chunk("sto")).await;
    log.ingest("session/update", &chunk("p")).await;
    assert_eq!(
        official_types(&drain(&mut events))
            .iter()
            .filter(|event| **event == "agent.session.turn.output_text.delta")
            .count(),
        2,
        "both chunks streamed before the cancel"
    );

    log.finish_turn("req-1", TurnOutcome::Completed("cancelled".into()))
        .await;
    let seen = drain(&mut events);
    let cancelled = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnCancelled { turn, .. }) => Some(turn),
            _ => None,
        })
        .expect("turn.cancelled");
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(
        official_types(&seen),
        [
            "agent.session.turn.output_text.done",
            "agent.session.turn.content_part.done",
            "agent.session.turn.item.done",
            "agent.session.turn.cancelled",
            "agent.session.idle",
        ],
        "deltas neither repeat the item nor change the cancelled terminal: {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Failed { .. }))),
        "cancelled output must not turn into a failure: {seen:?}"
    );
    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].payload["text"], json!("stop"));
}

#[tokio::test]
async fn interleaved_assistant_messages_are_ordered_by_arrival() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    // `msg-b` opens first and `msg-a` interleaves. Message ids must not decide
    // the output order; the order the streams opened does.
    log.ingest("session/update", &chunk_for("msg-b", "first"))
        .await;
    log.ingest("session/update", &chunk_for("msg-a", "second"))
        .await;
    log.ingest("session/update", &chunk_for("msg-b", "!")).await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    let done: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemDone {
                output_index, item, ..
            }) => Some((*output_index, item.phase.clone(), item.content.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        done,
        [
            (
                0,
                Some("commentary".to_owned()),
                vec![crate::domain::OfficialContent::OutputText {
                    text: "first!".to_owned(),
                }],
            ),
            (
                1,
                Some("final_answer".to_owned()),
                vec![crate::domain::OfficialContent::OutputText {
                    text: "second".to_owned(),
                }],
            ),
        ],
        "{seen:?}"
    );
}

#[tokio::test]
async fn message_and_thought_sharing_a_message_id_stay_separate() {
    // Peri assigns reasoning and answer chunks of one model call the same
    // `messageId`. Each combination must keep them in separate streams and only
    // project the answer.
    for (name, thought_first, has_thought, has_text) in [
        ("thought then text", true, true, true),
        ("text then thought", false, true, true),
        ("only thought", true, true, false),
        ("only text", false, false, true),
    ] {
        let Fixture {
            log,
            store,
            mut events,
        } = fixture().await;
        log.begin_turn("req-1", "turn_1").await.expect("turn");
        drain(&mut events);

        let thought = thought_for("msg-shared", "reasoning");
        let text = chunk_for("msg-shared", "answer");
        match (has_thought, has_text, thought_first) {
            (true, true, true) => {
                log.ingest("session/update", &thought).await;
                log.ingest("session/update", &text).await;
            }
            (true, true, false) => {
                log.ingest("session/update", &text).await;
                log.ingest("session/update", &thought).await;
            }
            (true, false, _) => log.ingest("session/update", &thought).await,
            (false, true, _) => log.ingest("session/update", &text).await,
            (false, false, _) => {}
        }
        log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
            .await;

        let seen = drain(&mut events);
        let done: Vec<_> = seen
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Official(OfficialEvent::TurnItemDone {
                    output_index, item, ..
                }) => Some((*output_index, item)),
                _ => None,
            })
            .collect();
        if has_text {
            assert_eq!(done.len(), 1, "{name}: {seen:?}");
            assert_eq!(done[0].0, 0, "{name}");
            assert_eq!(
                done[0].1.phase.as_deref(),
                Some("final_answer"),
                "{name}: {seen:?}"
            );
            assert_eq!(
                done[0].1.content,
                [crate::domain::OfficialContent::OutputText {
                    text: "answer".to_owned(),
                }],
                "{name}: the answer must not contain reasoning"
            );
        } else {
            assert!(
                done.is_empty(),
                "{name}: a thought-only turn has no official item: {seen:?}"
            );
            assert!(
                !seen.iter().any(|event| matches!(
                    event,
                    StreamEvent::Official(OfficialEvent::TurnItemAdded { .. })
                )),
                "{name}: a thought-only turn has no official item.added"
            );
        }

        let rows = store
            .swarm_items_after("agent-1", 0, 100)
            .await
            .expect("items");
        let completes: Vec<_> = rows
            .iter()
            .filter(|row| row.payload.get("complete") == Some(&json!(true)))
            .collect();
        let message_completes: Vec<_> = completes
            .iter()
            .filter(|row| row.kind == ItemKind::Message)
            .collect();
        let thought_completes: Vec<_> = completes
            .iter()
            .filter(|row| row.kind == ItemKind::Thought)
            .collect();

        assert_eq!(
            message_completes.len(),
            usize::from(has_text),
            "{name}: one message completion"
        );
        if let Some(row) = message_completes.first() {
            assert_eq!(row.payload["text"], json!("answer"), "{name}");
            assert_eq!(row.payload["phase"], json!("final_answer"), "{name}");
            assert_eq!(row.payload["outputIndex"], json!(0), "{name}");
        }
        assert_eq!(
            thought_completes.len(),
            usize::from(has_thought),
            "{name}: one thought completion"
        );
        if let Some(row) = thought_completes.first() {
            assert_eq!(row.payload["text"], json!("reasoning"), "{name}");
            assert!(
                row.payload.get("phase").is_none(),
                "{name}: thought carries no phase"
            );
            assert!(
                row.payload.get("outputIndex").is_none(),
                "{name}: thought carries no outputIndex"
            );
        }
        if let (Some(message), Some(thought)) =
            (message_completes.first(), thought_completes.first())
        {
            assert_ne!(
                message.item_id, thought.item_id,
                "{name}: answer and reasoning need distinct item ids"
            );
        }
    }
}

#[tokio::test]
async fn a_late_thought_stream_does_not_steal_the_final_answer() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    log.ingest("session/update", &chunk_for("msg-answer", "answer"))
        .await;
    // A later reasoning chunk has its own message id, so only the output-kind
    // filter (not the shared-id split) can keep it from becoming final.
    log.ingest(
        "session/update",
        &thought_for("msg-thought", "late reasoning"),
    )
    .await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    let done: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemDone {
                output_index, item, ..
            }) => Some((*output_index, item)),
            _ => None,
        })
        .collect();
    assert_eq!(done.len(), 1, "{seen:?}");
    assert_eq!(done[0].0, 0);
    assert_eq!(done[0].1.phase.as_deref(), Some("final_answer"));
    assert_eq!(
        done[0].1.content,
        [crate::domain::OfficialContent::OutputText {
            text: "answer".to_owned(),
        }]
    );
}

#[tokio::test]
async fn child_messages_never_become_official_items_or_output_indices() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    // The child chunk arrives first: it must neither claim output 0 nor become
    // the final answer.
    log.ingest(
        "session/update",
        &child_chunk_for("msg-child", "child answer"),
    )
    .await;
    log.ingest("session/update", &chunk_for("msg-root-1", "first answer"))
        .await;
    log.ingest("session/update", &chunk_for("msg-root-2", "second answer"))
        .await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    let done: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemDone {
                output_index, item, ..
            }) => Some((*output_index, item.phase.clone(), item.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(done.len(), 2, "{seen:?}");
    assert_eq!(done[0].0, 0);
    assert_eq!(done[0].1.as_deref(), Some("commentary"));
    assert_eq!(
        done[0].2.content,
        [crate::domain::OfficialContent::OutputText {
            text: "first answer".to_owned(),
        }]
    );
    assert_eq!(done[1].0, 1);
    assert_eq!(done[1].1.as_deref(), Some("final_answer"));
    assert_eq!(
        done[1].2.content,
        [crate::domain::OfficialContent::OutputText {
            text: "second answer".to_owned(),
        }]
    );

    let rows = store
        .swarm_items_after("agent-1", 0, 100)
        .await
        .expect("items");
    let child_complete = rows
        .iter()
        .find(|row| {
            row.kind == ItemKind::Message
                && row.payload.get("complete") == Some(&json!(true))
                && !row.source.is_root()
        })
        .expect("child completion row");
    assert_eq!(child_complete.source.agent_id, "child:child-1");
    assert_eq!(child_complete.payload["text"], json!("child answer"));
    assert!(
        child_complete.payload.get("phase").is_none(),
        "child rows carry no phase"
    );
    assert!(
        child_complete.payload.get("outputIndex").is_none(),
        "child rows carry no outputIndex"
    );
    assert!(
        done.iter()
            .all(|(_, _, item)| item.id != child_complete.item_id),
        "child item must not appear in official item.done"
    );
    assert!(
        !seen.iter().any(|event| matches!(
            event,
            StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. })
                if item.id == child_complete.item_id
        )),
        "child item must not appear in official item.added"
    );
}

/// ILOG-1: a turn with interleaved messages, reasoning, tool traffic and both
/// approval facts writes exactly one row per item, in the order the streams
/// opened. Only root assistant messages carry `phase`/`outputIndex`.
#[tokio::test]
async fn one_row_per_stream_per_turn() {
    let mut spec = McpToolSpec::new("server-a", "https://mcp.example.test/mcp");
    spec.require_approval = Some(json!("always"));
    let tools = vec![spec];
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(SwarmSessionRow {
            mcp_tools: tools.clone(),
            ..session_row()
        })
        .await
        .expect("session row");
    let (channel, mut events) = broadcast::channel(64);
    let log = Arc::new(
        ItemLog::new(
            "agent-1",
            Arc::clone(&store),
            channel,
            Arc::new(AtomicU64::new(0)),
        )
        .with_approval_declarations(&tools),
    );

    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    log.ingest("session/update", &chunk_for("msg-b", "first"))
        .await;
    log.ingest("session/update", &chunk_for("msg-a", "second"))
        .await;
    log.ingest("session/update", &thought_for("msg-t", "why"))
        .await;
    log.ingest("session/update", &tool_call("call-1", "read a"))
        .await;
    log.ingest("session/update", &tool_result("call-1", "done"))
        .await;
    let start = log
        .begin_permission(
            &json!(7),
            &json!({
                "_meta": { "peri.mcp": { "server": "server-a", "tool": "search" } },
                "subject": {"type":"tool_call", "toolCall": {
                    "toolCallId": "call-1",
                    "title": "search",
                    "rawInput": { "q": "x" },
                }},
            }),
        )
        .await
        .expect("permission recorded");
    assert_eq!(start, PermissionStart::Pending);
    let request_id = log.required_actions()[0]["request_id"]
        .as_str()
        .expect("request id")
        .to_owned();
    log.respond_approval(
        &request_id,
        ApprovalDecision::Approve,
        Some("input-1".into()),
    )
    .await;

    // No chunk is persisted; these four rows are the tool and approval items.
    let before_terminal = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(
        before_terminal.len(),
        4,
        "tool_call, tool_result and both approval facts: {before_terminal:?}"
    );
    assert!(
        before_terminal
            .iter()
            .all(|row| row.payload.get("delta").is_none()),
        "no chunk is persisted"
    );

    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(
        rows.len(),
        7,
        "four item rows plus two merged assistant rows and one thought: {rows:?}"
    );
    let messages: Vec<_> = rows
        .iter()
        .filter(|row| row.kind == ItemKind::Message && row.payload["role"] == json!("assistant"))
        .collect();
    assert_eq!(messages.len(), 2, "one merged row per message stream");
    assert_eq!(messages[0].payload["text"], json!("first"));
    assert_eq!(messages[0].payload["phase"], json!("commentary"));
    assert_eq!(messages[0].payload["outputIndex"], json!(0));
    assert_eq!(messages[1].payload["text"], json!("second"));
    assert_eq!(messages[1].payload["phase"], json!("final_answer"));
    assert_eq!(messages[1].payload["outputIndex"], json!(1));
    let thought = rows
        .iter()
        .find(|row| row.kind == ItemKind::Thought)
        .expect("thought row");
    assert_eq!(thought.payload["text"], json!("why"));
    assert!(
        thought.payload.get("phase").is_none(),
        "a thought is not an official output"
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.kind == ItemKind::Approval)
            .count(),
        2,
        "the pending fact and the settlement are each one row"
    );
    // Seq stays the ordering cursor: rows are contiguous and strictly increasing.
    let seqs: Vec<u64> = rows.iter().map(|row| row.seq).collect();
    assert!(
        seqs.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{seqs:?}"
    );
}

/// A chunk that arrives after the turn terminal must not extend the merged row
/// or open a stream for the next turn's flush.
#[tokio::test]
async fn a_late_chunk_after_the_terminal_is_dropped() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest("session/update", &chunk("hi")).await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let merged = items(&drain(&mut events));
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].payload["text"], json!("hi"));

    log.ingest("session/update", &chunk("late")).await;

    assert!(
        drain(&mut events).is_empty(),
        "a chunk after the terminal is neither stored nor broadcast"
    );
    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(
        rows.len(),
        1,
        "the durable text stays the terminal's: {rows:?}"
    );
    assert_eq!(rows[0].payload["text"], json!("hi"));
    assert_eq!(store.swarm_last_seq("agent-1").await.expect("seq"), 1);
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        row.state,
        SessionState::Idle,
        "a late chunk must not reopen the session"
    );
}

/// Recovered root output has no gateway turn: its buffered text is still
/// written as one merged row, without official frames or phase metadata.
#[tokio::test]
async fn recovered_root_flushes_one_merged_row_without_official_frames() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.ingest("session/update", &chunk("hel")).await;
    log.ingest("session/update", &chunk("lo")).await;
    let buffered = drain(&mut events);
    assert_eq!(deltas(&buffered).len(), 2, "chunks stream live");
    assert!(
        official_types(&buffered).is_empty(),
        "recovered chunks have no turn, so no official added/delta frame: {buffered:?}"
    );

    log.finish_recovered_root().await;

    let seen = drain(&mut events);
    let written = items(&seen);
    assert_eq!(written.len(), 1, "one merged row for the recovered stream");
    assert_eq!(written[0].payload["text"], json!("hello"));
    assert_eq!(written[0].payload["complete"], json!(true));
    assert_eq!(
        written[0].payload["recovered"],
        json!(true),
        "recovered text is marked as belonging to no turn: {:?}",
        written[0].payload
    );
    assert!(
        written[0].payload.get("phase").is_none(),
        "recovered text belongs to no turn: {:?}",
        written[0].payload
    );
    assert!(written[0].payload.get("outputIndex").is_none());
    assert!(
        official_types(&seen).is_empty(),
        "no turn is open, so no official frame may name one: {seen:?}"
    );
    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].payload["text"], json!("hello"));
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// A merged payload over the store budget keeps its identity and cursor but is
/// stored as the truncation marker; live clients still saw every chunk.
#[tokio::test]
async fn an_oversized_stream_is_one_truncated_row() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    let huge = "x".repeat(crate::domain::item::MAX_PAYLOAD_BYTES + 1);
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest("session/update", &chunk(&huge)).await;
    let live = deltas(&drain(&mut events));
    assert_eq!(live.len(), 1);
    assert_eq!(
        live[0].payload["text"].as_str().map(str::len),
        Some(huge.len()),
        "the live chunk is not truncated"
    );

    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1, "the stream is one row even when truncated");
    assert!(
        rows[0].truncated,
        "the merged row exceeds the payload budget"
    );
    assert_eq!(rows[0].payload["_truncated"], json!(true));
    assert!(
        rows[0].payload["originalBytes"]
            .as_u64()
            .expect("originalBytes")
            > u64::try_from(crate::domain::item::MAX_PAYLOAD_BYTES).expect("budget"),
        "the marker reports the oversized payload: {:?}",
        rows[0].payload
    );
    assert_eq!(rows[0].seq, 1);
    assert_eq!(store.swarm_last_seq("agent-1").await.expect("seq"), 1);
}

/// ILOG-7: a slow consumer loses events (including live deltas), is told once
/// with `gap`, and recovers by resuming from the last persisted item seq.
#[tokio::test]
async fn a_lagged_subscriber_can_resume_from_the_last_item() {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row())
        .await
        .expect("session row");
    // Capacity 2 plus a receiver that does not read: the third broadcast below
    // is dropped from the channel.
    let (channel, mut events) = broadcast::channel(2);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    // Consume the turn-start frames (a lagged `try_recv` still advances the
    // cursor) so the next three broadcasts are the ones the subscriber misses.
    while let Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) = events.try_recv() {}

    log.ingest("session/update", &chunk("hel")).await; // delta + 3 official
    log.ingest("session/update", &tool_call("call-1", "read"))
        .await; // item seq 1
    log.ingest("session/update", &chunk("lo")).await; // delta + 1 official

    let skipped = loop {
        match events.recv().await {
            Ok(_) => continue,
            Err(broadcast::error::RecvError::Lagged(count)) => break count,
            Err(broadcast::error::RecvError::Closed) => panic!("channel closed before lag"),
        }
    };
    assert_eq!(
        skipped, 5,
        "the first chunk's custom item and official introduction, the persisted item, \
         and the next two events were dropped: non-persisted frames share the channel"
    );
    // The SSE writer ends here: one gap frame names the dropped upper bound.
    // Non-persisted official/delta frames inflate the count, so `toSeq` may
    // exceed the session cursor; the durable item stays readable.
    let gap = crate::dispatch::wire::FrameWriter::new(0).render_gap(
        1,
        skipped,
        crate::domain::GapReason::Lag,
    );
    assert!(gap.starts_with("event: gap"), "{gap}");
    assert_eq!(
        gap, "event: gap\ndata: {\"fromSeq\":1,\"toSeq\":5,\"reason\":\"lag\"}\n\n",
        "the gap starts after the last delivered item seq"
    );

    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    // Reconnect from the last item the slow consumer saw. The cursor stayed at
    // 0 (the gap starts at seq 1), so the replay must return the tool call the
    // consumer missed before the merged message.
    let resumed = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(
        resumed.len(),
        2,
        "the missed tool call and the complete row are both after cursor 0"
    );
    assert_eq!(resumed[0].kind, ItemKind::ToolCall);
    assert_eq!(resumed[0].seq, 1);
    assert_eq!(resumed[0].payload["toolCallId"], json!("call-1"));
    assert_eq!(resumed[0].payload["title"], json!("read"));
    assert_eq!(resumed[1].kind, ItemKind::Message);
    assert_eq!(resumed[1].seq, 2);
    assert_eq!(resumed[1].payload["text"], json!("hello"));
    assert_eq!(resumed[1].payload["complete"], json!(true));

    // A subscriber that already received the tool call resumes after seq 1 and
    // still reads the merged row; only the deltas were lost.
    let after_tool_call = store
        .swarm_items_after("agent-1", 1, 10)
        .await
        .expect("rows");
    assert_eq!(
        after_tool_call.len(),
        1,
        "the complete row is after the last received item"
    );
    assert_eq!(after_tool_call[0].payload["text"], json!("hello"));
    assert_eq!(after_tool_call[0].payload["complete"], json!(true));
}

/// ILOG-6: a single turn emits the fixed official family in order; no chunk
/// adds or removes an official frame.
#[tokio::test]
async fn a_single_turn_keeps_the_official_sequence() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    let (_, user_item_id) = log
        .record_user_input(Some("input-1"), "hello?")
        .await
        .expect("user item");
    // The real turn id is derived from the accepted user item; the deferred
    // `turn.created`/`item.added` frames wait for that turn to start.
    log.begin_turn("req-1", &turn_id_for_item(&user_item_id))
        .await
        .expect("turn");
    log.ingest("session/update", &chunk("hel")).await;
    log.ingest("session/update", &chunk("lo")).await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    assert_eq!(
        official_types(&seen),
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
        "{seen:?}"
    );
    let user_ids: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnItemAdded { item, .. })
                if item.role == "user" =>
            {
                Some(item.id.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(user_ids, [user_item_id]);
}

#[tokio::test]
async fn failed_turn_reports_error_between_turn_and_session_failure() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    log.finish_turn(
        "req-1",
        TurnOutcome::Failed {
            code: -32603,
            message: "model refused".to_owned(),
        },
    )
    .await;

    let seen = drain(&mut events);
    assert_eq!(
        official_types(&seen),
        ["agent.session.turn.failed", "error", "agent.session.failed",],
        "{seen:?}"
    );
    let error = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::Error {
                session_id, error, ..
            }) => Some((session_id, error)),
            _ => None,
        })
        .expect("error frame");
    assert_eq!(error.0, "agent-1");
    assert_eq!(error.1.code, "internal_error");
    assert_eq!(error.1.kind, "internal_error");
    assert_eq!(error.1.param, None);
    assert_eq!(error.1.message, "model refused");
}
