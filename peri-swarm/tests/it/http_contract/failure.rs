use super::*;

struct FailingStore {
    inner: MemorySwarmStore,
    fail_put_input: bool,
    fail_append_item: bool,
}

#[async_trait]
impl SwarmStore for FailingStore {
    async fn swarm_upsert_session(&self, row: SwarmSessionRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_session(row).await
    }

    async fn swarm_create_hosted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        require_existing: bool,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_create_hosted_session(row, binding, require_existing)
            .await
    }
    async fn swarm_get_session(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmSessionRow>, StoreError> {
        self.inner.swarm_get_session(logical_id).await
    }

    async fn swarm_update_session(&self, update: SwarmSessionUpdate) -> Result<(), StoreError> {
        self.inner.swarm_update_session(update).await
    }

    async fn swarm_patch_session(&self, patch: SwarmSessionPatch) -> Result<(), StoreError> {
        self.inner.swarm_patch_session(patch).await
    }

    async fn swarm_list_sessions(
        &self,
        window: &SessionsWindow,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_list_sessions(window).await
    }

    async fn swarm_unsettled_sessions(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_unsettled_sessions(after, limit).await
    }

    async fn swarm_delete_session(&self, logical_id: &str) -> Result<(), StoreError> {
        self.inner.swarm_delete_session(logical_id).await
    }

    async fn swarm_append_item(&self, row: SwarmItemRow) -> Result<(), StoreError> {
        if self.fail_append_item {
            return Err(StoreError::Unavailable("append disabled".to_owned()));
        }
        self.inner.swarm_append_item(row).await
    }

    async fn swarm_append_items(
        &self,
        rows: &[SwarmItemRow],
        progress: Option<SwarmSessionUpdate>,
    ) -> Result<(), StoreError> {
        if self.fail_append_item {
            return Err(StoreError::Unavailable("append disabled".to_owned()));
        }
        self.inner.swarm_append_items(rows, progress).await
    }

    async fn swarm_items_after(
        &self,
        logical_id: &str,
        after: u64,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner.swarm_items_after(logical_id, after, limit).await
    }

    async fn swarm_items_before(
        &self,
        logical_id: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner
            .swarm_items_before(logical_id, before, limit)
            .await
    }

    async fn swarm_item_page(
        &self,
        logical_id: &str,
        order: ItemOrder,
        after: Option<u64>,
        limit: u32,
    ) -> Result<SwarmItemPage, StoreError> {
        self.inner
            .swarm_item_page(logical_id, order, after, limit)
            .await
    }

    async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError> {
        self.inner.swarm_last_seq(logical_id).await
    }

    async fn swarm_get_item(
        &self,
        logical_id: &str,
        item_id: &str,
    ) -> Result<Option<SwarmItemRow>, StoreError> {
        self.inner.swarm_get_item(logical_id, item_id).await
    }

    async fn swarm_put_input(&self, row: SwarmInputRow) -> Result<InputPut, StoreError> {
        if self.fail_put_input {
            return Err(StoreError::Unavailable("queue disabled".to_owned()));
        }
        self.inner.swarm_put_input(row).await
    }

    async fn swarm_get_input(
        &self,
        logical_id: &str,
        input_id: &str,
    ) -> Result<Option<SwarmInputRow>, StoreError> {
        self.inner.swarm_get_input(logical_id, input_id).await
    }

    async fn swarm_set_input_state(
        &self,
        logical_id: &str,
        input_id: &str,
        state: InputState,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_set_input_state(logical_id, input_id, state)
            .await
    }

    async fn swarm_put_binding(&self, row: SwarmBindingRow) -> Result<(), StoreError> {
        self.inner.swarm_put_binding(row).await
    }

    async fn swarm_get_binding(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SwarmBindingRow>, StoreError> {
        self.inner.swarm_get_binding(logical_env_id).await
    }

    async fn swarm_environment_in_use(&self, logical_env_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_environment_in_use(logical_env_id).await
    }

    async fn swarm_delete_binding_if_unreferenced(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_delete_binding_if_unreferenced(logical_env_id)
            .await
    }

    async fn swarm_list_bindings(
        &self,
        after: Option<&str>,
        order: ItemOrder,
        limit: u32,
    ) -> Result<Vec<SwarmBindingRow>, StoreError> {
        self.inner.swarm_list_bindings(after, order, limit).await
    }

    async fn swarm_upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_turn(row).await
    }

    async fn swarm_record_turn_usage(
        &self,
        logical_id: &str,
        turn_id: &str,
        created_at: i64,
        started_at: Option<i64>,
        usage: &serde_json::Value,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_record_turn_usage(logical_id, turn_id, created_at, started_at, usage)
            .await
    }

    async fn swarm_get_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_get_turn(logical_id, turn_id).await
    }

    async fn swarm_latest_failed_turn(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_latest_failed_turn(logical_id).await
    }

    async fn swarm_turn_page(
        &self,
        logical_id: &str,
        window: &TurnsWindow,
    ) -> Result<Vec<SwarmTurnRow>, StoreError> {
        self.inner.swarm_turn_page(logical_id, window).await
    }

    async fn swarm_session_usage_turns(
        &self,
        logical_id: &str,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_session_usage_turns(logical_id, limit)
            .await
    }

    async fn swarm_turn_usage_window(
        &self,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_turn_usage_window(start_at, end_at, limit)
            .await
    }

    async fn swarm_transition_turns(
        &self,
        logical_id: &str,
        turn_id: Option<&str>,
        transition: peri_swarm::store::TurnTransition,
    ) -> Result<u64, StoreError> {
        self.inner
            .swarm_transition_turns(logical_id, turn_id, transition)
            .await
    }

    async fn swarm_close_open_turns(
        &self,
        logical_id: &str,
        status: peri_swarm::domain::TurnStatus,
        completed_at: i64,
        error: Option<Value>,
    ) -> Result<u64, StoreError> {
        self.inner
            .swarm_close_open_turns(logical_id, status, completed_at, error)
            .await
    }
    async fn swarm_has_open_turn(&self, logical_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_has_open_turn(logical_id).await
    }
}

async fn failing_router(fail_put_input: bool, fail_append_item: bool) -> (Router, TempDir) {
    let store = Arc::new(FailingStore {
        inner: MemorySwarmStore::new(),
        fail_put_input,
        fail_append_item,
    });
    let service = Arc::new(InMemorySwarmService::new(store, ServiceConfig::default()));
    harness_with_service(service, 15_000)
}

#[tokio::test]
async fn queue_failure_maps_to_503_and_is_not_receipted() {
    let (router, _workspace) = failing_router(true, false).await;
    let (_, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(value["created"], json!(true), "{value}");

    let input_id = uuid::Uuid::now_v7().to_string();
    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": input_id, "text": "hello" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(value["error"]["code"], json!("queue_unavailable"));
}

#[tokio::test]
async fn append_failure_maps_to_502_upstream_unavailable() {
    let (router, _workspace) = failing_router(false, true).await;
    send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;

    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "text": "hello"
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(value["error"]["code"], json!("upstream_unavailable"));
}
