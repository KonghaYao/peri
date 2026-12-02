use std::sync::Arc;

use super::*;
use crate::domain::{EventCursor, ItemOrder};
use crate::service::UpdateField;
use crate::store::MemorySwarmStore;

fn create_command(logical_id: &str, cwd: &str) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: LogicalId::parse(logical_id).expect("logical id"),
        cwd: std::path::PathBuf::from(cwd),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment: EnvironmentKind::None,
        environment_id: None,
        vault_ids: crate::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

fn submission(input_id: &str, text: &str) -> InputSubmission {
    InputSubmission {
        input_id: input_id.to_owned(),
        kind: InputKind::User,
        mode: InputMode::Turn,
        text: Some(text.to_owned()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

async fn submit(service: &InMemorySwarmService, logical_id: &str, input_id: &str, text: &str) {
    let id = LogicalId::parse(logical_id).expect("logical id");
    service
        .submit_input(&id, submission(input_id, text))
        .await
        .expect("submit");
}

#[tokio::test]
async fn create_honors_the_reserved_root_session_id() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let reserved = "0192f0c5-0000-7000-8000-000000000042".to_owned();
    let mut command = create_command("agent-01", "/tmp/agent-01");
    command.root_session_id = Some(reserved.clone());
    let created = service.create_session(command).await.expect("create");
    assert_eq!(created.session.root_session_id, reserved);
    // The identity is retained by the repeat create through the store.
    let repeated = service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("repeat create");
    assert!(!repeated.created);
    assert_eq!(repeated.session.root_session_id, reserved);
}

#[tokio::test]
async fn create_then_get_returns_the_same_identity() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let created = service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    assert!(created.created);
    assert_eq!(created.session.logical_id, "agent-01");
    assert_eq!(created.session.id, "agent-01");
    assert_eq!(created.session.object, "agent.session");
    assert_eq!(created.session.state, SessionState::Idle);
    assert_eq!(created.session.last_item_seq, 0);
    assert!(created.session.sandbox.is_none());
    assert_eq!(created.session.environment.kind, EnvironmentKind::None);

    let fetched = service
        .get_session(&LogicalId::parse("agent-01").expect("id"))
        .await
        .expect("get");
    assert_eq!(fetched.root_session_id, created.session.root_session_id);
    assert_eq!(fetched.cwd, "/tmp/agent-01");
}

#[tokio::test]
async fn create_reuses_identity_and_rejects_changes() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");

    let reused = service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("reuse");
    assert!(!reused.created);

    let conflict = service
        .create_session(create_command("agent-01", "/tmp/other"))
        .await
        .expect_err("cwd conflict");
    assert_eq!(conflict.code(), ErrorCode::IdentityConflict);

    let mut with_instructions = create_command("agent-01", "/tmp/agent-01");
    with_instructions.instructions = Some("do the thing".to_owned());
    let conflict = service
        .create_session(with_instructions)
        .await
        .expect_err("instructions conflict");
    assert_eq!(conflict.code(), ErrorCode::IdentityConflict);
}

#[tokio::test]
async fn model_must_match_the_deployment_config() {
    let service = InMemorySwarmService::in_memory(ServiceConfig {
        model: Some("deployment-model".to_owned()),
        ..ServiceConfig::default()
    });
    let mut command = create_command("agent-01", "/tmp/agent-01");
    command.model = Some("other-model".to_owned());
    let error = service.create_session(command).await.expect_err("model");
    assert_eq!(error.code(), ErrorCode::ModelNotSupported);
}

#[tokio::test]
async fn input_idempotency_and_conflict() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    let id = LogicalId::parse("agent-01").expect("id");

    let first = service
        .submit_input(&id, submission("input-1", "hello"))
        .await
        .expect("first");
    assert_eq!(first.disposition, Disposition::Inserted);
    // One user message at acceptance plus the fake assistant reply.
    assert_eq!(first.last_item_seq, 2);

    let replay = service
        .submit_input(&id, submission("input-1", "hello"))
        .await
        .expect("replay");
    assert_eq!(replay.disposition, Disposition::Existing);
    assert_eq!(replay.last_item_seq, 2);

    let conflict = service
        .submit_input(&id, submission("input-1", "different"))
        .await
        .expect_err("conflict");
    assert_eq!(conflict.code(), ErrorCode::InputConflict);

    let page = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await
        .expect("items");
    assert_eq!(
        page.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [1, 2],
        "a replayed inputId must not append a second user item"
    );
    assert_eq!(page.items[0].payload["role"], serde_json::json!("user"));
    assert_eq!(page.items[0].payload["text"], serde_json::json!("hello"));
    assert_eq!(page.items[0].item_id, "itim_input_input-1");
    assert_eq!(
        page.items[1].payload["text"],
        serde_json::json!("fake-echo: hello")
    );
}

#[tokio::test]
async fn empty_input_is_rejected() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    let id = LogicalId::parse("agent-01").expect("id");
    let mut empty = submission("input-1", "");
    empty.text = Some("  ".to_owned());
    let error = service.submit_input(&id, empty).await.expect_err("empty");
    assert_eq!(error.code(), ErrorCode::EmptyInput);
}

#[tokio::test]
async fn turn_in_progress_and_steer() {
    let service = InMemorySwarmService::in_memory(ServiceConfig {
        turn_policy: TurnPolicy::Manual,
        ..ServiceConfig::default()
    });
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    let id = LogicalId::parse("agent-01").expect("id");
    service
        .submit_input(&id, submission("input-1", "long task"))
        .await
        .expect("first");
    let session = service.get_session(&id).await.expect("get");
    assert_eq!(session.state, SessionState::Running);

    let error = service
        .submit_input(&id, submission("input-2", "second"))
        .await
        .expect_err("busy");
    assert_eq!(error.code(), ErrorCode::TurnInProgress);
    assert_eq!(error.details()["suggest"], serde_json::json!("steer"));

    let mut steer = submission("input-3", "adjust");
    steer.mode = InputMode::Steer;
    let accepted = service.submit_input(&id, steer).await.expect("steer");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    // user(1) + fake reply(2) + steered user input(3).
    assert_eq!(accepted.last_item_seq, 3);
    let page = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await
        .expect("items");
    assert_eq!(page.items[2].payload["role"], serde_json::json!("user"));
    assert_eq!(page.items[2].payload["text"], serde_json::json!("adjust"));
}

#[tokio::test]
async fn create_on_a_running_session_is_refused_before_recording_the_input() {
    let service = InMemorySwarmService::in_memory(ServiceConfig {
        turn_policy: TurnPolicy::Manual,
        ..ServiceConfig::default()
    });
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    let id = LogicalId::parse("agent-01").expect("id");
    service
        .submit_input(&id, submission("input-1", "long task"))
        .await
        .expect("first");
    assert_eq!(
        service.get_session(&id).await.expect("get").state,
        SessionState::Running
    );
    let before = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await
        .expect("items");

    // Both create modes follow the same admission rule: a create that replays
    // its initial input on a busy session is refused before the user item is
    // recorded, so no opener is left behind for a turn that cannot start.
    for defer in [false, true] {
        let mut command = create_command("agent-01", "/tmp/agent-01");
        command.initial_input = Some("replayed".to_owned());
        command.defer_initial_turn = defer;
        let error = service
            .create_session(command)
            .await
            .expect_err("running create");
        assert_eq!(error.code(), ErrorCode::TurnInProgress);
    }
    let after = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await
        .expect("items");
    assert_eq!(
        after.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        before.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        "a refused create must not append a stray user item"
    );
}

#[tokio::test]
async fn control_input_is_recorded_without_a_turn() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    let id = LogicalId::parse("agent-01").expect("id");
    let mut control = submission("input-1", "cancel");
    control.kind = InputKind::Control;
    let outcome = service.submit_input(&id, control).await.expect("control");
    assert_eq!(outcome.disposition, Disposition::Inserted);
    assert_eq!(outcome.last_item_seq, 0);
    assert_eq!(
        service.get_session(&id).await.expect("get").state,
        SessionState::Idle
    );
}

#[tokio::test]
async fn pagination_is_stable_in_both_orders() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    for index in 1..=5 {
        submit(
            &service,
            "agent-01",
            &format!("input-{index}"),
            &format!("message {index}"),
        )
        .await;
    }
    let id = LogicalId::parse("agent-01").expect("id");

    let first = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 2,
            },
        )
        .await
        .expect("page 1");
    assert_eq!(
        first.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(first.next_cursor, Some(2));
    assert!(first.has_more);
    // Five turns, each appending user + fake assistant.
    assert_eq!(first.last_item_seq, 10);

    let second = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: Some(2),
                after_id: None,
                limit: 2,
            },
        )
        .await
        .expect("page 2");
    assert_eq!(
        second.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [3, 4]
    );
    assert_eq!(second.next_cursor, Some(4));

    let third = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: Some(8),
                after_id: None,
                limit: 2,
            },
        )
        .await
        .expect("page 3");
    assert_eq!(
        third.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [9, 10]
    );
    assert_eq!(third.next_cursor, None);
    assert!(!third.has_more);

    let newest = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Desc,
                after: None,
                after_id: None,
                limit: 2,
            },
        )
        .await
        .expect("desc 1");
    assert_eq!(
        newest.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [10, 9]
    );
    assert_eq!(newest.next_cursor, Some(9));

    let older = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Desc,
                after: Some(9),
                after_id: None,
                limit: 2,
            },
        )
        .await
        .expect("desc 2");
    assert_eq!(
        older.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [8, 7]
    );

    let oldest = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Desc,
                after: Some(3),
                after_id: None,
                limit: 2,
            },
        )
        .await
        .expect("desc 3");
    assert_eq!(
        oldest.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [2, 1]
    );
    assert_eq!(oldest.next_cursor, None);
}

#[tokio::test]
async fn subscribe_replays_from_the_cursor() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    for index in 1..=3 {
        submit(
            &service,
            "agent-01",
            &format!("input-{index}"),
            &format!("message {index}"),
        )
        .await;
    }
    let id = LogicalId::parse("agent-01").expect("id");
    let subscription = service
        .subscribe(&id, EventCursor::after(1))
        .await
        .expect("subscribe");
    let seqs: Vec<u64> = subscription
        .backlog()
        .iter()
        .filter_map(StreamEvent::item_seq)
        .collect();
    assert_eq!(seqs, [2, 3, 4, 5, 6]);
    assert_eq!(
        subscription
            .tail()
            .load(std::sync::atomic::Ordering::Relaxed),
        6,
        "the subscription tail is the persisted MAX(seq)"
    );
}

#[tokio::test]
async fn stream_is_opened_before_the_first_turn_executes() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let id = LogicalId::parse("agent-01").expect("id");
    let subscription = service.open_stream(&id).await;
    let mut command = create_command("agent-01", "/tmp/agent-01");
    command.initial_input = Some("hello".to_owned());
    service.create_session(command).await.expect("create");

    let (backlog, mut live) = subscription.into_parts();
    assert!(backlog.is_empty());
    // The input is logged before the turn starts, so a stream opened first sees
    // the user frame even though the create call runs the turn synchronously.
    // The official `turn.created` and the user's `turn.item.added` follow the
    // persisted frame, as the official replay does.
    let user = live.recv().await.expect("user item");
    assert_eq!(user.item_seq(), Some(1));
    match user {
        StreamEvent::Item(item) => {
            assert_eq!(item.kind, ItemKind::Message);
            assert_eq!(item.payload["role"], serde_json::json!("user"));
            assert_eq!(item.payload["text"], serde_json::json!("hello"));
        }
        other => panic!("expected the user item, got {other:?}"),
    }
    let created = live.recv().await.expect("session in progress");
    assert!(
        matches!(
            created,
            StreamEvent::Official(OfficialEvent::SessionInProgress { .. })
        ),
        "{created:?}"
    );
    let created = live.recv().await.expect("turn created");
    assert!(
        matches!(
            created,
            StreamEvent::Official(OfficialEvent::TurnCreated { .. })
        ),
        "{created:?}"
    );
    let in_progress = live.recv().await.expect("turn in progress");
    assert!(
        matches!(
            in_progress,
            StreamEvent::Official(OfficialEvent::TurnInProgress { .. })
        ),
        "{in_progress:?}"
    );
    let added = live.recv().await.expect("user item added");
    assert!(
        matches!(
            added,
            StreamEvent::Official(OfficialEvent::TurnItemAdded { .. })
        ),
        "{added:?}"
    );
    let started = live.recv().await.expect("started");
    assert!(matches!(
        started,
        StreamEvent::Turn(TurnEvent::Started { .. })
    ));
    let item = live.recv().await.expect("assistant item");
    assert_eq!(item.item_seq(), Some(2));
    let added = live.recv().await.expect("assistant item added");
    assert!(
        matches!(
            added,
            StreamEvent::Official(OfficialEvent::TurnItemAdded { .. })
        ),
        "{added:?}"
    );
    let part = live.recv().await.expect("content part added");
    assert!(
        matches!(
            part,
            StreamEvent::Official(OfficialEvent::TurnContentPartAdded { .. })
        ),
        "{part:?}"
    );
    let text = live.recv().await.expect("output text done");
    assert!(
        matches!(
            text,
            StreamEvent::Official(OfficialEvent::TurnOutputTextDone { .. })
        ),
        "{text:?}"
    );
    let part = live.recv().await.expect("content part done");
    assert!(
        matches!(
            part,
            StreamEvent::Official(OfficialEvent::TurnContentPartDone { .. })
        ),
        "{part:?}"
    );
    let done = live.recv().await.expect("item done");
    assert!(
        matches!(
            done,
            StreamEvent::Official(OfficialEvent::TurnItemDone { .. })
        ),
        "{done:?}"
    );
    let completed = live.recv().await.expect("completed");
    assert!(matches!(
        completed,
        StreamEvent::Turn(TurnEvent::Completed { .. })
    ));
    let official = live.recv().await.expect("official turn completed");
    assert!(
        matches!(
            official,
            StreamEvent::Official(OfficialEvent::TurnCompleted { .. })
        ),
        "{official:?}"
    );
    let idle = live.recv().await.expect("session idle");
    assert!(
        matches!(
            idle,
            StreamEvent::Official(OfficialEvent::SessionIdle { .. })
        ),
        "{idle:?}"
    );

    assert_eq!(
        service.calls(),
        vec![
            ServiceCall::OpenStream("agent-01".to_owned()),
            ServiceCall::CreateSession("agent-01".to_owned()),
        ]
    );
}

#[tokio::test]
async fn deferred_create_returns_the_first_turn_without_running_it() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let id = LogicalId::parse("agent-01").expect("id");
    let subscription = service.open_stream(&id).await;
    let mut command = create_command("agent-01", "/tmp/agent-01");
    command.initial_input = Some("hello".to_owned());
    command.defer_initial_turn = true;

    let created = service.create_session(command).await.expect("create");
    assert!(created.created);
    let pending = created.pending_initial.clone().expect("deferred turn");
    assert_eq!(pending.text, "hello");
    assert_eq!(pending.logical_id, id);
    // Acceptance happened; execution did not. Recording the user item marks
    // the session running, exactly as an accepted `POST /events` does.
    assert_eq!(
        created.session.last_item_seq, 1,
        "defer records only the user item"
    );
    assert_eq!(created.session.state, SessionState::Running);
    let page = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await
        .expect("items");
    assert_eq!(page.items.len(), 1, "no assistant item before the turn");
    assert_eq!(page.items[0].payload["role"], serde_json::json!("user"));

    // The pre-create subscription saw the user item and its official frames,
    // but neither the gateway `turn` frames nor a terminal.
    let (backlog, mut live) = subscription.into_parts();
    assert!(backlog.is_empty());
    let user = live.recv().await.expect("user item");
    assert_eq!(user.item_seq(), Some(1));
    let progress = live.recv().await.expect("session in progress");
    assert!(matches!(
        progress,
        StreamEvent::Official(OfficialEvent::SessionInProgress { .. })
    ));
    let created_event = live.recv().await.expect("turn created");
    assert!(matches!(
        created_event,
        StreamEvent::Official(OfficialEvent::TurnCreated { .. })
    ));
    let in_progress = live.recv().await.expect("turn in progress");
    assert!(matches!(
        in_progress,
        StreamEvent::Official(OfficialEvent::TurnInProgress { .. })
    ));
    let added = live.recv().await.expect("user item added");
    assert!(matches!(
        added,
        StreamEvent::Official(OfficialEvent::TurnItemAdded { .. })
    ));
    assert!(
        matches!(
            live.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "the deferred turn has not started"
    );
}

#[tokio::test]
async fn a_keyed_initial_input_replay_records_one_user_item_and_one_turn() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let id = LogicalId::parse("agent-01").expect("id");
    let mut command = create_command("agent-01", "/tmp/agent-01");
    command.initial_input = Some("hello".to_owned());
    command.initial_input_id = Some("input-key-1".to_owned());
    command.defer_initial_turn = true;

    let created = service
        .create_session(command.clone())
        .await
        .expect("create");
    let pending = created.pending_initial.expect("deferred turn");
    service.run_pending_turn(pending).await.expect("run");

    // The same receipt key is a replay: no second user item, no second turn.
    let replay = service
        .create_session(command.clone())
        .await
        .expect("replay");
    assert!(!replay.created);
    assert!(
        replay.pending_initial.is_none(),
        "a keyed replay must not open a second turn"
    );
    assert_eq!(replay.session.last_item_seq, 2, "user item plus its reply");
    let page = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await
        .expect("items");
    assert_eq!(page.items.len(), 2, "the replay added no user item");
    assert_eq!(page.items[0].payload["role"], serde_json::json!("user"));
    assert_eq!(
        page.items[0].payload["inputId"],
        serde_json::json!("input-key-1")
    );

    // A different key is new intent and is accepted normally.
    let mut next = command;
    next.initial_input = Some("again".to_owned());
    next.initial_input_id = Some("input-key-2".to_owned());
    next.defer_initial_turn = false;
    let accepted = service.create_session(next).await.expect("different key");
    assert!(!accepted.created);
    assert!(accepted.pending_initial.is_none());
    assert_eq!(
        accepted.session.last_item_seq, 4,
        "the second input ran its own turn"
    );
}

#[tokio::test]
async fn pending_initial_does_not_cross_the_actor_boundary() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let mut command = create_command("agent-01", "/tmp/agent-01");
    command.initial_input = Some("hello".to_owned());
    command.defer_initial_turn = true;
    let created = service.create_session(command).await.expect("create");
    assert!(
        created.pending_initial.is_some(),
        "the deferred turn is returned to the caller that runs it"
    );

    // `#[serde(skip)]` keeps execution state out of the actor envelope: the
    // gateway deserializes the reply and must not see a pending turn it would
    // wrongly run (`design §4.3`).
    let value = serde_json::to_value(&created).expect("serialize");
    assert!(
        value.get("pendingInitial").is_none(),
        "the envelope carries no execution state: {value}"
    );
    let decoded: CreateSessionResult = serde_json::from_value(value).expect("deserialize");
    assert!(
        decoded.pending_initial.is_none(),
        "a decoded create reply never carries a pending turn"
    );
    assert!(decoded.created, "the durable fields survive the round trip");
}

#[tokio::test]
async fn deferred_first_turn_streams_the_complete_turn_when_run() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let id = LogicalId::parse("agent-01").expect("id");
    let subscription = service.open_stream(&id).await;
    let mut command = create_command("agent-01", "/tmp/agent-01");
    command.initial_input = Some("hello".to_owned());
    command.defer_initial_turn = true;
    let created = service.create_session(command).await.expect("create");
    let pending = created.pending_initial.expect("deferred turn");

    service.run_pending_turn(pending).await.expect("run");

    let (backlog, mut live) = subscription.into_parts();
    assert!(backlog.is_empty());
    let mut events = Vec::new();
    while let Ok(event) = live.try_recv() {
        events.push(event);
    }
    assert_eq!(
        events
            .iter()
            .filter_map(StreamEvent::item_seq)
            .collect::<Vec<_>>(),
        [1, 2],
        "the user item, then the assistant completion"
    );
    let official_names: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(official) => Some(official.event_type().to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(
        official_names,
        [
            "agent.session.in_progress",
            "agent.session.turn.created",
            "agent.session.turn.in_progress",
            "agent.session.turn.item.added",
            "agent.session.turn.item.added",
            "agent.session.turn.content_part.added",
            "agent.session.turn.output_text.done",
            "agent.session.turn.content_part.done",
            "agent.session.turn.item.done",
            "agent.session.turn.completed",
            "agent.session.idle",
        ],
        "the official sequence is complete"
    );
    assert!(matches!(
        events[5],
        StreamEvent::Turn(TurnEvent::Started { .. })
    ));
    assert!(matches!(
        events[12],
        StreamEvent::Turn(TurnEvent::Completed { .. })
    ));
    assert!(matches!(
        events[14],
        StreamEvent::Official(OfficialEvent::SessionIdle { .. })
    ));
}

#[tokio::test]
async fn sequence_resumes_from_the_store_after_restart() {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let first = InMemorySwarmService::new(store.clone(), ServiceConfig::default());
    first
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    submit(&first, "agent-01", "input-1", "before restart").await;
    drop(first);

    let second = InMemorySwarmService::new(store, ServiceConfig::default());
    submit(&second, "agent-01", "input-2", "after restart").await;
    let id = LogicalId::parse("agent-01").expect("id");
    let page = second
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await
        .expect("items");
    assert_eq!(
        page.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert_eq!(page.last_item_seq, 4);
    assert_eq!(page.items[0].payload["role"], serde_json::json!("user"));
    assert_eq!(page.items[2].payload["role"], serde_json::json!("user"));
    assert_eq!(
        page.items[2].payload["text"],
        serde_json::json!("after restart")
    );
}

#[tokio::test]
async fn oversized_payload_is_marked_truncated() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    service
        .create_session(create_command("agent-01", "/tmp/agent-01"))
        .await
        .expect("create");
    let text = "x".repeat(1024 * 1024 + 64);
    submit(&service, "agent-01", "input-1", &text).await;
    let id = LogicalId::parse("agent-01").expect("id");
    let page = service
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await
        .expect("items");
    let item = &page.items[0];
    assert!(item.truncated);
    assert_eq!(item.payload["_truncated"], serde_json::json!(true));
    assert!(item.payload["originalBytes"].as_u64().expect("bytes") > 1024 * 1024);
}

#[tokio::test]
async fn unknown_session_is_404_for_every_read() {
    let service = InMemorySwarmService::in_memory(ServiceConfig::default());
    let id = LogicalId::parse("missing").expect("id");
    assert_eq!(
        service.get_session(&id).await.expect_err("get").code(),
        ErrorCode::UnknownAgent
    );
    assert_eq!(
        service
            .submit_input(&id, submission("input-1", "hello"))
            .await
            .expect_err("submit")
            .code(),
        ErrorCode::UnknownAgent
    );
    assert_eq!(
        service
            .list_items(
                &id,
                ItemsWindow {
                    order: ItemOrder::Asc,
                    after: None,
                    after_id: None,
                    limit: 10,
                },
            )
            .await
            .expect_err("items")
            .code(),
        ErrorCode::UnknownAgent
    );
    assert_eq!(
        service
            .subscribe(&id, EventCursor::START)
            .await
            .expect_err("subscribe")
            .code(),
        ErrorCode::UnknownAgent
    );
}

#[path = "in_memory_test_replay_a.rs"]
mod replay_a;
#[path = "in_memory_test_replay_b.rs"]
mod replay_b;
#[path = "in_memory_test_replay_c.rs"]
mod replay_c;

#[path = "in_memory_test_replay_support.rs"]
mod replay_support;
