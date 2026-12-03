use std::sync::atomic::Ordering;

use super::*;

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
    assert!(service.channels.lock().is_empty());
}
