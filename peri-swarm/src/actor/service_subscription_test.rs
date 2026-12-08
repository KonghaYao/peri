use std::sync::atomic::Ordering;

use super::*;
use crate::service::SwarmService;

/// [回归测试] 网关重启后，订阅先回放持久数据，再跟随新宿主写入。
#[tokio::test]
async fn a_cold_subscription_replays_persisted_items_and_follows_later_appends() {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row(Vec::new()))
        .await
        .unwrap();
    store
        .swarm_append_item(SwarmItemRow {
            logical_id: LOGICAL_ID.to_owned(),
            seq: 1,
            item_id: "itim_previous".to_owned(),
            kind: ItemKind::Message,
            source: ItemSource::root(),
            payload: json!({"role":"user","text":"previous request"}),
            created_at: "2026-11-21T00:00:00Z".to_owned(),
            truncated: false,
        })
        .await
        .unwrap();

    let service = AcpSwarmService::new(Arc::clone(&store), ActorServiceConfig::default());
    let id = logical_id();
    let subscription = service.subscribe(&id, EventCursor::START).await.unwrap();
    assert!(!service.is_live(&id));
    assert!(subscription.backlog().iter().any(|event| matches!(
        event, StreamEvent::Item(item) if item.seq == 1 && item.payload["text"] == "previous request"
    )));
    assert!(subscription.backlog().iter().any(|event| matches!(
        event, StreamEvent::Official(event) if event.event_type() == "agent.session.turn.created"
    )));
    let tail = subscription.tail();
    assert_eq!(tail.load(Ordering::Relaxed), 1);

    let (_, mut live) = subscription.into_parts();
    let hub = service.hub_for(LOGICAL_ID);
    let log = ItemLog::new(LOGICAL_ID, store, hub.sender, hub.tail);
    let (seq, _) = log
        .record_user_input(Some("new-input"), "new message")
        .await
        .unwrap();
    assert_eq!(seq, 2);
    assert_eq!(tail.load(Ordering::Relaxed), 2);
    assert!(matches!(live.try_recv(), Ok(StreamEvent::Item(item)) if item.seq == 2));
}

/// [回归测试] 订阅未知会话时返回 404，不分配事件通道。
#[tokio::test]
async fn a_tail_subscription_to_an_unknown_session_fails_before_allocating_a_hub() {
    let service = AcpSwarmService::in_memory(ActorServiceConfig::default());
    let error = service
        .subscribe(&logical_id(), EventCursor::Tail)
        .await
        .expect_err("a missing persisted session remains unknown");
    assert_eq!(error.code(), ErrorCode::UnknownAgent);
    assert!(service.hub.lock().is_none());
}

/// `sessions.list` sees a pending approval only through the executor overlay;
/// the shared production layer applies it to the row projection.
#[tokio::test]
async fn the_live_pending_approval_is_the_list_overlay() {
    use crate::domain::{ItemOrder, SessionStatus, SessionsWindow};

    let fixture = fixture(false).await;
    let request_id = pending_approval(&fixture).await;
    let id = logical_id();

    let overlay = fixture
        .service
        .live_overlay(&id)
        .await
        .unwrap()
        .expect("a live runtime reports an overlay");
    assert!(!overlay.recovering);
    assert_eq!(overlay.required_actions.len(), 1);
    assert_eq!(overlay.required_actions[0]["request_id"], json!(request_id));

    // A cold executor holds no live approval: the overlay is runtime state.
    let cold: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let cold_service = AcpSwarmService::new(Arc::clone(&cold), ActorServiceConfig::default());
    cold.swarm_upsert_session(session_row(Vec::new()))
        .await
        .unwrap();
    assert!(cold_service.live_overlay(&id).await.unwrap().is_none());

    // The overlay probes only rows that can own a live host. An open turn
    // persists `running`, so make the fixture row match its live runtime.
    let mut running = fixture
        .store
        .swarm_get_session(LOGICAL_ID)
        .await
        .unwrap()
        .expect("fixture row");
    running.state = SessionState::Running;
    fixture
        .store
        .swarm_upsert_session(running)
        .await
        .expect("running row");

    let production = crate::service::ProductionSwarmService::with_commands(
        fixture.store.clone(),
        None,
        Arc::clone(&fixture.service),
    );
    let page = production
        .list_sessions(SessionsWindow {
            order: ItemOrder::Asc,
            after: None,
            limit: 10,
            agent_id: None,
            metadata: Default::default(),
        })
        .await
        .expect("list");
    let view = page
        .data
        .iter()
        .find(|view| view.id == LOGICAL_ID)
        .expect("the live session is listed");
    assert_eq!(view.status, SessionStatus::RequiresAction);
    assert_eq!(view.required_actions.len(), 1);
    assert_eq!(view.required_actions[0]["request_id"], json!(request_id));
}
