use std::sync::atomic::Ordering;

use super::*;
use crate::actor::service::SessionFactory;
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

    let service = AcpSwarmService::new(Arc::clone(&store), ActorServiceConfig::cluster_closed());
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
    let log = ItemLog::new(LOGICAL_ID, store, hub.sender(), hub.tail());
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
    let service = AcpSwarmService::in_memory(ActorServiceConfig::cluster_closed());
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
    let cold_service =
        AcpSwarmService::new(Arc::clone(&cold), ActorServiceConfig::cluster_closed());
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

/// 每会话预算按接收端计数：第 N+1 个 503，drop 即归还名额。
#[tokio::test]
async fn the_subscription_budget_rejects_one_over_the_limit_and_a_drop_releases_it() {
    let service =
        AcpSwarmService::in_memory(ActorServiceConfig::cluster_closed()).with_max_subscriptions(2);
    let id = logical_id();

    let first = service.open_stream(&id).await.expect("first");
    let second = service.open_stream(&id).await.expect("second");
    let error = service
        .open_stream(&id)
        .await
        .expect_err("the third registration exceeds the budget");
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(error.kind(), ErrorKind::Unavailable, "D4: 503, not 502");
    assert_eq!(
        error.details()["reason"],
        json!("subscription_budget_exhausted")
    );

    drop(first);
    let replacement = service.open_stream(&id).await.expect("a drop frees a slot");
    drop((second, replacement));
    assert_eq!(service.hub_for(LOGICAL_ID).receiver_count(), 0);
}

/// D6 默认每会话 32 个活动订阅，与宿主无关的预订阅也计数。
#[tokio::test]
async fn the_default_budget_is_thirty_two_active_subscriptions() {
    let service = AcpSwarmService::in_memory(ActorServiceConfig::cluster_closed());
    let id = logical_id();
    let mut held = Vec::new();
    for _ in 0..32 {
        held.push(service.open_stream(&id).await.expect("within the budget"));
    }
    let error = service
        .open_stream(&id)
        .await
        .expect_err("the 33rd registration exceeds the default budget");
    assert_eq!(
        error.details()["reason"],
        json!("subscription_budget_exhausted")
    );
    drop(held);
    service
        .open_stream(&id)
        .await
        .expect("dropping every viewer returns the budget");
}

/// 代次结束必须主动通知订阅：旧 runtime 仍持有 sender 克隆时，drop sender
/// 不足以让接收端 EOF（删除/休眠的“无遗留”依赖这条）。
#[tokio::test]
async fn ending_the_hub_closes_subscribers_even_while_a_writer_clone_lives() {
    let service = AcpSwarmService::in_memory(ActorServiceConfig::cluster_closed());
    let id = logical_id();
    let subscription = service.open_stream(&id).await.expect("pre-subscribe");
    let (_, mut live) = subscription.into_parts();
    // 模拟正在拆除的 ItemLog：它持有同一个广播 sender。
    let _writer = service.hub_for(LOGICAL_ID).sender();

    service.end_hub(LOGICAL_ID, crate::domain::GapReason::Deleted);

    let closed = tokio::time::timeout(std::time::Duration::from_secs(2), live.recv())
        .await
        .expect("the stream ends promptly");
    assert!(matches!(
        closed,
        Err(tokio::sync::broadcast::error::RecvError::Closed)
    ));
    assert_eq!(service.hub_for(LOGICAL_ID).receiver_count(), 0);
}

/// 删除会话终止订阅并归还预算，重连得到新的空通道。
#[tokio::test]
async fn deleting_a_session_ends_its_subscription_and_frees_the_budget() {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row(Vec::new()))
        .await
        .expect("session row");
    let service = AcpSwarmService::new(Arc::clone(&store), ActorServiceConfig::cluster_closed())
        .with_max_subscriptions(1);
    let id = logical_id();
    let subscription = service
        .subscribe(&id, EventCursor::Tail)
        .await
        .expect("subscribed");
    let (_, mut live) = subscription.into_parts();

    service.delete_session(&id).await.expect("delete");

    let closed = tokio::time::timeout(std::time::Duration::from_secs(2), live.recv())
        .await
        .expect("delete ends the stream");
    assert!(matches!(
        closed,
        Err(tokio::sync::broadcast::error::RecvError::Closed)
    ));
    // 预算只有一个名额：删除后立刻可以重新预订阅（新代次、新通道）。
    service
        .open_stream(&id)
        .await
        .expect("the deleted generation released its budget");
}

/// key 不匹配在分配通道之前失败，不留下 hub。
#[tokio::test]
async fn a_key_mismatch_fails_before_a_hub_is_allocated() {
    let factory = SessionFactory::per_activation(
        Arc::new(MemorySwarmStore::new()),
        ActorServiceConfig::cluster_closed(),
        None,
    );
    let service = factory.executor(logical_id());
    let error = service
        .open_stream(&LogicalId::parse("agent-other").expect("id"))
        .await
        .expect_err("a keyed executor serves one key");
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert!(service.hub.lock().is_none());
}
