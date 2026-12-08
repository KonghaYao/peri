use super::*;

#[tokio::test]
async fn a_failed_turn_persists_its_customer_safe_error() {
    struct FailingAppendStore {
        inner: Arc<MemorySwarmStore>,
    }

    #[async_trait]
    impl SwarmStore for FailingAppendStore {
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
            // Acceptance records the user item; only the turn's assistant
            // output fails, so the failure happens inside `run_turn`.
            if row.payload.get("role").and_then(Value::as_str) == Some("assistant") {
                return Err(StoreError::Unavailable("append disabled".to_owned()));
            }
            self.inner.swarm_append_item(row).await
        }
        async fn swarm_append_items(
            &self,
            rows: &[SwarmItemRow],
            progress: Option<SwarmSessionUpdate>,
        ) -> Result<(), StoreError> {
            if rows
                .iter()
                .any(|row| row.payload.get("role").and_then(Value::as_str) == Some("assistant"))
            {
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
            usage: &Value,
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
        async fn swarm_close_open_turns(
            &self,
            logical_id: &str,
            status: TurnStatus,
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

    let workspace = tempfile::tempdir().expect("workspace");
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config = SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config");
    let inner = Arc::new(MemorySwarmStore::new());
    let store = Arc::new(FailingAppendStore {
        inner: Arc::clone(&inner),
    });
    let service = Arc::new(InMemorySwarmService::new(
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        ServiceConfig::default(),
    ));
    let router = build_router(AppState::new(service, Arc::new(config)));
    let harness = Harness {
        router,
        _workspace: workspace,
        store: Arc::clone(&inner),
    };

    create(&harness, json!({ "logicalId": "agent-f" })).await;
    let (status, error) = submit(&harness, "agent-f", 9, "fail this turn").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{error}");
    assert_eq!(error["error"]["code"], json!("upstream_unavailable"));
    assert!(
        harness
            .store
            .swarm_get_turn("agent-f", &turn_id(9))
            .await
            .expect("turn")
            .is_some(),
        "the failed turn row must exist"
    );

    let (status, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-f/turns",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let turns = page["data"].as_array().expect("data");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["status"], json!("failed"));
    assert_eq!(turns[0]["error"]["code"], json!("internal_error"));
    assert!(turns[0]["error"]["message"]
        .as_str()
        .is_some_and(|message| !message.is_empty()));
    assert!(turns[0]["completed_at"].as_i64().is_some());

    let (status, turn) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions/agent-f/turns/{}", turn_id(9)),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(turn["error"], turns[0]["error"]);
}

// ── explicit 404 for unmappable official resources ─────────────────────────

#[tokio::test]
async fn unmappable_official_resources_return_gateway_json_404() {
    let harness = harness();
    let cases = [
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/traces",
            "sessions.traces",
        ),
        (
            Method::POST,
            "/v1/agents/sessions/agent-x/traces",
            "sessions.traces",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/artifacts",
            "sessions.artifacts",
        ),
        (
            Method::POST,
            "/v1/agents/sessions/agent-x/artifacts",
            "sessions.artifacts",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/artifacts/art_1",
            "sessions.artifacts",
        ),
        (
            Method::DELETE,
            "/v1/agents/sessions/agent-x/artifacts/art_1",
            "sessions.artifacts",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/artifacts/art_1/content",
            "sessions.artifacts.content",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/subagents/sub_1/items",
            "sessions.subagents.items",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/subagents/sub_1/turns",
            "sessions.subagents.turns",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/subagents/sub_1/turns/turn_1",
            "sessions.subagents.turns",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/subagents/sub_1/turns/turn_1/items",
            "sessions.subagents.turns.items",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/turns/turn_1/items",
            "sessions.turns.items",
        ),
    ];
    for (method, path, resource) in cases {
        let body = matches!(method, Method::POST).then(|| json!({}));
        let (status, error) = send(&harness.router, method.clone(), path, body, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {error}");
        assert_eq!(
            error["error"]["code"],
            json!("unsupported_contract"),
            "{method} {path}"
        );
        assert_eq!(error["error"]["details"]["resource"], json!(resource));
        assert!(error["error"]["message"]
            .as_str()
            .expect("message")
            .contains(resource));

        let (status, _) = send(&harness.router, method, path, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "the Bearer gate must run before the explicit 404: {path}"
        );
    }
}

// ── turn usage and the Agent-metrics window ────────────────────────────────

/// The gateway's persisted usage shape (`domain::TurnUsage`), cumulative for
/// one turn.
fn usage_json(input: u64, output: u64, cache_read: u64, cache_creation: u64) -> Value {
    let total = input + output + cache_read + cache_creation;
    json!({
        "input_tokens": input,
        "output_tokens": output,
        "cache_read_tokens": cache_read,
        "cache_creation_tokens": cache_creation,
        "total_tokens": total,
        "context_used": 100,
        "context_size": 200_000,
        "model": "claude-test",
        "request_id": format!("req-{total}"),
        "calls": 1,
    })
}

/// The persisted shape of a turn whose only observation is a call receipt
/// (`tokensReported=false`): a call happened, but no token was reported.
fn receipt_usage_json(request_id: &str) -> Value {
    json!({
        "model": "claude-test",
        "request_id": request_id,
        "request_ids": [request_id],
        "model_calls": 1,
        "coverage": "none",
    })
}

/// The persisted shape of a turn with one fully reported call.
fn reported_usage_json(input: u64, output: u64) -> Value {
    json!({
        "input_tokens": input,
        "output_tokens": output,
        "total_tokens": input + output,
        "context_used": 100,
        "context_size": 200_000,
        "model": "claude-test",
        "request_id": "req-reported",
        "request_ids": ["req-reported"],
        "calls": 1,
        "model_calls": 1,
        "coverage": "complete",
    })
}

async fn seed_turn_with_usage(
    harness: &Harness,
    logical_id: &str,
    turn: &str,
    created_at: i64,
    usage: Option<Value>,
) {
    harness
        .store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: logical_id.to_owned(),
            turn_id: turn.to_owned(),
            status: TurnStatus::Completed,
            created_at,
            started_at: Some(created_at),
            completed_at: Some(created_at + 1),
            error: None,
            usage,
            subagent_id: None,
        })
        .await
        .expect("turn row");
}

#[tokio::test]
async fn retrieve_aggregates_turn_usage_and_metrics_cover_the_window() {
    let harness = harness();
    for id in ["agent-usage-a", "agent-usage-b"] {
        let (status, created) = create(&harness, json!({ "logicalId": id })).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
    }
    seed_turn_with_usage(
        &harness,
        "agent-usage-a",
        "turn-a-1",
        100,
        Some(usage_json(10, 2, 3, 1)),
    )
    .await;
    seed_turn_with_usage(
        &harness,
        "agent-usage-a",
        "turn-a-2",
        300,
        Some(usage_json(20, 4, 0, 0)),
    )
    .await;
    seed_turn_with_usage(
        &harness,
        "agent-usage-b",
        "turn-b-1",
        200,
        Some(usage_json(5, 1, 0, 0)),
    )
    .await;
    // A turn without a usage observation is real, but it is not a token fact.
    seed_turn_with_usage(&harness, "agent-usage-b", "turn-b-2", 350, None).await;

    let (status, session) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-usage-a",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let usage = &session["usage"];
    assert_eq!(usage["input_tokens"], json!(30), "{session}");
    assert_eq!(usage["output_tokens"], json!(6));
    assert_eq!(usage["cache_read_tokens"], json!(3));
    assert_eq!(usage["cache_creation_tokens"], json!(1));
    assert_eq!(usage["total_tokens"], json!(40));
    assert_eq!(usage["turns"], json!(2));
    assert_eq!(usage["calls"], json!(2));
    assert_eq!(usage["model"], json!("claude-test"));
    // These fixtures are pre-upgrade rows: they carry `calls` but no
    // `model_calls`, so the aggregate is explicitly unknown instead of claiming
    // a complete picture.
    assert_eq!(usage["coverage"], json!("unknown"));
    assert_eq!(usage["turns_without_model_calls"], json!(2));
    assert!(usage.get("model_calls").is_none(), "{session}");

    let (status, first_turn) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-usage-a/turns/turn-a-1",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_turn}");
    assert_eq!(first_turn["usage"]["total_tokens"], json!(16));

    let (status, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    for item in page["data"].as_array().expect("data") {
        assert_eq!(
            item["usage"],
            Value::Null,
            "list does not scan turns per row: {item}"
        );
    }

    // [100s, 250s] covers turn-a-1 and turn-b-1. Turn-b-2 has no token fact,
    // so agent-b still reports its one measured turn.
    let (status, metrics) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/metrics?start_time=100000000&end_time=250000000",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{metrics}");
    assert_eq!(metrics["start_time"], json!(100_000_000));
    assert_eq!(metrics["end_time"], json!(250_000_000));
    let sessions = metrics["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 2, "{metrics}");
    assert_eq!(
        sessions[0]["session_id"],
        json!("agent-usage-a"),
        "sorted by total tokens desc: {metrics}"
    );
    assert_eq!(sessions[0]["input_tokens"], json!(10));
    assert_eq!(sessions[0]["total_tokens"], json!(16));
    assert_eq!(sessions[0]["agent_id"], json!("root"));
    assert_eq!(sessions[0]["model"], json!("claude-test"));
    let stored = stored_session(&harness, "agent-usage-a").await;
    assert_eq!(
        sessions[0]["last_active_at"],
        json!(stored.last_activity_at)
    );
    assert_eq!(sessions[1]["session_id"], json!("agent-usage-b"));
    assert_eq!(sessions[1]["total_tokens"], json!(6));
    assert_eq!(sessions[1]["turns"], json!(1));
    assert_eq!(metrics["totals"]["turns"], json!(2));
    assert_eq!(metrics["totals"]["total_tokens"], json!(22));
    assert_eq!(metrics["totals"]["calls"], json!(2));
    assert_eq!(metrics["totals"]["coverage"], json!("unknown"));
    assert_eq!(metrics["totals"]["turns_without_model_calls"], json!(2));
    assert_eq!(metrics["truncated"], json!(false));

    // [300s, 400s] holds only agent-a's later turn.
    let (status, later) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/metrics?start_time=300000000&end_time=400000000",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{later}");
    let sessions = later["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "{later}");
    assert_eq!(sessions[0]["total_tokens"], json!(24));
    assert_eq!(later["totals"]["turns"], json!(1));
}

#[tokio::test]
async fn a_receipt_only_turn_is_usage_not_absence_and_metrics_agree() {
    let harness = harness();
    create(&harness, json!({ "logicalId": "agent-mixed" })).await;
    seed_turn_with_usage(
        &harness,
        "agent-mixed",
        "turn-receipt",
        100,
        Some(receipt_usage_json("req-receipt")),
    )
    .await;
    seed_turn_with_usage(
        &harness,
        "agent-mixed",
        "turn-reported",
        200,
        Some(reported_usage_json(30, 3)),
    )
    .await;

    let (status, session) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-mixed",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let usage = &session["usage"];
    assert_eq!(usage["turns"], json!(2), "{session}");
    assert_eq!(usage["calls"], json!(1), "only one call reported tokens");
    assert_eq!(usage["model_calls"], json!(2), "both calls were observed");
    assert_eq!(usage["coverage"], json!("partial"));
    assert_eq!(usage["total_tokens"], json!(33));
    assert!(
        usage.get("turns_without_model_calls").is_none(),
        "{session}"
    );

    let (status, receipt_turn) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-mixed/turns/turn-receipt",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt_turn}");
    let turn_usage = &receipt_turn["usage"];
    assert_eq!(turn_usage["model_calls"], json!(1));
    assert_eq!(turn_usage["coverage"], json!("none"));
    for key in [
        "input_tokens",
        "output_tokens",
        "total_tokens",
        "calls",
        "cache_read_tokens",
        "cache_creation_tokens",
    ] {
        assert!(
            turn_usage.get(key).is_none(),
            "a receipt must not fabricate `{key}`: {receipt_turn}"
        );
    }

    let (status, metrics) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/metrics?start_time=0&end_time=300000000",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{metrics}");
    let sessions = metrics["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "{metrics}");
    for key in ["turns", "calls", "model_calls", "coverage", "total_tokens"] {
        assert_eq!(
            sessions[0][key], usage[key],
            "metrics and session.usage disagree on `{key}`"
        );
        assert_eq!(
            metrics["totals"][key], usage[key],
            "totals and session.usage disagree on `{key}`"
        );
    }
}

#[tokio::test]
async fn usage_aggregates_are_absent_when_nothing_was_observed() {
    let harness = harness();
    create(&harness, json!({ "logicalId": "agent-quiet" })).await;
    seed_turn_with_usage(&harness, "agent-quiet", "turn-quiet", 100, None).await;

    let (status, session) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-quiet",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    assert_eq!(
        session["usage"],
        Value::Null,
        "no observation must not read as zero tokens: {session}"
    );

    let (status, metrics) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/metrics?start_time=0&end_time=100000000",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{metrics}");
    assert!(
        metrics["sessions"].as_array().expect("sessions").is_empty(),
        "a usage-less session is not reported: {metrics}"
    );
    assert_eq!(metrics["totals"]["turns"], json!(0));
    assert!(metrics["totals"].get("total_tokens").is_none());
}

#[tokio::test]
async fn agent_metrics_rejects_an_unbounded_or_inverted_window() {
    let harness = harness();
    let (status, _) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/metrics",
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the report is behind the Bearer gate"
    );

    let (status, error) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/metrics?start_time=200000000&end_time=100000000",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], json!("invalid_query"));
    assert_eq!(error["error"]["details"]["field"], json!("start_time"));

    // 31 days is the maximum window; one microsecond more is refused.
    let span = 31i64 * 24 * 60 * 60 * 1_000_000;
    let (status, error) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/metrics?start_time=0&end_time={}", span + 1),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], json!("invalid_query"));
    assert_eq!(error["error"]["details"]["field"], json!("start_time"));

    let (status, error) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/metrics?limit=0",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["details"]["field"], json!("limit"));
}
