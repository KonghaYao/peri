use super::*;

pub(super) fn official_ids(events: &[StreamEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(official) => Some((
                official.event_type().to_owned(),
                official.event_id().to_owned(),
            )),
            _ => None,
        })
        .collect()
}

pub(super) async fn seed_session(service: &InMemorySwarmService, logical_id: &str) {
    service
        .create_session(create_command(logical_id, "/tmp"))
        .await
        .expect("create");
}

pub(super) async fn append_message(
    service: &InMemorySwarmService,
    logical_id: &str,
    item_id: &str,
    payload: serde_json::Value,
) -> u64 {
    append_message_from(service, logical_id, item_id, ItemSource::root(), payload).await
}

pub(super) async fn append_message_from(
    service: &InMemorySwarmService,
    logical_id: &str,
    item_id: &str,
    source: ItemSource,
    payload: serde_json::Value,
) -> u64 {
    let id = LogicalId::parse(logical_id).expect("logical id");
    service
        .append_item_with_id(
            &id,
            ItemKind::Message,
            source,
            payload,
            Some(item_id.to_owned()),
        )
        .await
        .expect("append")
}

pub(super) async fn set_state(
    service: &InMemorySwarmService,
    logical_id: &str,
    state: SessionState,
) {
    let id = LogicalId::parse(logical_id).expect("logical id");
    service
        .set_session_state(&id, state, None)
        .await
        .expect("state");
}
