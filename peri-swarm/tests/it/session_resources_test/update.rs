use super::*;

#[tokio::test]
async fn update_replaces_and_clears_official_fields() {
    let harness = harness();
    create(
        &harness,
        json!({
            "logicalId": "agent-u",
            "model": "model-1",
            "metadata": { "keep": "yes", "drop": "no" },
            "prompt_cache_options": { "ttl": "30m" }
        }),
    )
    .await;

    // The official `sessions.update` verb is POST; PATCH was never part of the
    // official surface and must not stay reachable as a second spelling.
    let (status, _) = send(
        &harness.router,
        Method::PATCH,
        "/v1/agents/sessions/agent-u",
        Some(json!({ "metadata": {} })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    let (status, updated) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-u",
        Some(json!({
            "metadata": { "only": "one" },
            "prompt_cache_options": { "ttl": "12h" }
        })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["metadata"], json!({ "only": "one" }));
    assert_eq!(updated["prompt_cache_options"]["ttl"], json!("12h"));
    assert_eq!(updated["agent"]["model"], json!("model-1"));

    let (status, cleared) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-u",
        Some(json!({ "metadata": null, "prompt_cache_options": null })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["metadata"], json!({}));
    assert_eq!(cleared["prompt_cache_options"], json!(null));

    // Omitted fields keep their value.
    let (status, unchanged) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-u",
        Some(json!({})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged["agent"]["model"], json!("model-1"));

    let (status, model) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-u",
        Some(json!({ "agent": { "model": "model-2" } })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{model}");
    assert_eq!(model["agent"]["model"], json!("model-2"));

    // `agent.tools` uses the same normalizer as create; an empty array clears.
    let with_tools = json!([{
        "type": "mcp",
        "server_label": "deepwiki",
        "server_url": "https://mcp.example.test/mcp"
    }]);
    create(
        &harness,
        json!({ "logicalId": "agent-tools", "agent": { "tools": with_tools } }),
    )
    .await;
    assert_eq!(
        harness
            .store
            .swarm_get_session("agent-tools")
            .await
            .expect("row")
            .expect("session")
            .mcp_tools
            .len(),
        1
    );
    let (status, _) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-tools",
        Some(json!({ "agent": { "tools": [] } })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(harness
        .store
        .swarm_get_session("agent-tools")
        .await
        .expect("row")
        .expect("session")
        .mcp_tools
        .is_empty());

    let (status, error) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-u",
        Some(json!({ "review": "auto_review" })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], json!("invalid_request"), "{error}");
    assert_eq!(error["error"]["details"]["supported"], json!(false));

    // Shape-valid `reasoning`/`service_tier` updates (including the reset
    // spelling) are a stated `422 unsupported_contract`; malformed shapes stay
    // the precise `400`.
    for (body, param, reason) in [
        (
            json!({ "agent": { "reasoning": { "effort": "high" } } }),
            "agent.reasoning",
            "reasoning_policy_unavailable",
        ),
        (
            json!({ "agent": { "reasoning": null } }),
            "agent.reasoning",
            "reasoning_policy_unavailable",
        ),
        (
            json!({ "agent": { "service_tier": "flex" } }),
            "agent.service_tier",
            "service_tier_unavailable",
        ),
        (
            json!({ "agent": { "service_tier": null } }),
            "agent.service_tier",
            "service_tier_unavailable",
        ),
    ] {
        let (status, error) = send(
            &harness.router,
            Method::POST,
            "/v1/agents/sessions/agent-u",
            Some(body),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(
            error["error"]["code"],
            json!("unsupported_contract"),
            "{error}"
        );
        assert_eq!(error["error"]["details"]["param"], json!(param), "{error}");
        assert_eq!(
            error["error"]["details"]["reason"],
            json!(reason),
            "{error}"
        );
    }

    let (status, error) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-u",
        Some(json!({ "agent": { "service_tier": "turbo" } })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], json!("invalid_input"), "{error}");
    assert_eq!(
        error["error"]["details"]["field"],
        json!("agent.service_tier")
    );

    let (status, error) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-u",
        Some(json!({ "unknown": true })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], json!("unknown_field"));

    let (status, missing) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-missing",
        Some(json!({ "metadata": {} })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], json!("unknown_agent"));
}

/// An explicit `{"metadata": {}}` is a non-empty top-level object, so it must
/// not take the `{}` empty-update no-op path: it clears the stored column.
/// Omitting `metadata` while changing another field keeps it, which
/// distinguishes the two shapes the official SDK can send.
#[tokio::test]
async fn explicit_empty_metadata_clears_while_omitted_metadata_is_kept() {
    let harness = harness();
    let (status, created) = create(
        &harness,
        json!({
            "logicalId": "agent-clear-metadata",
            "metadata": { "keep": "yes", "drop": "no" },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    // Omitted `metadata` is `Keep`, even though another field changes.
    let (status, kept) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-clear-metadata",
        Some(json!({ "agent": { "model": "model-2" } })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["metadata"], json!({ "keep": "yes", "drop": "no" }));
    let row = stored_session(&harness, "agent-clear-metadata").await;
    assert_eq!(row.metadata.len(), 2);
    assert_eq!(row.metadata.get("keep").map(String::as_str), Some("yes"));

    // Explicit `{}` is `Clear`, not the empty-update no-op.
    let (status, cleared) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-clear-metadata",
        Some(json!({ "metadata": {} })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["metadata"], json!({}));
    // The response alone cannot prove the write: read the stored row.
    let row = stored_session(&harness, "agent-clear-metadata").await;
    assert!(row.metadata.is_empty(), "{:?}", row.metadata);
}

/// Official `sessions.update` allows `update(id)` / `update(id, null)`.
/// Omitted body is sent as `{}` with JSON content-type; an explicit `null`
/// sends no body and no content-type. All three spellings are empty updates,
/// not a `415`, and none may write any row.
#[tokio::test]
async fn update_accepts_an_absent_or_null_body_as_a_no_op() {
    let harness = harness();
    let (status, created) = create(
        &harness,
        json!({
            "logicalId": "agent-noop",
            "model": "model-1",
            "metadata": { "keep": "yes" },
            "prompt_cache_options": { "ttl": "30m" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let before = stored_session(&harness, "agent-noop").await;

    for (label, content_type, body) in [
        ("no body, no content-type", None, ""),
        ("empty body, text/plain", Some("text/plain"), ""),
        ("JSON null", Some("application/json"), "null"),
        // The official SDK's default `update(id)` body.
        ("JSON empty object", Some("application/json"), "{}"),
    ] {
        let (status, session) = send_raw(
            &harness,
            "/v1/agents/sessions/agent-noop",
            content_type,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label}: {session}");
        assert_eq!(session["agent"]["model"], json!("model-1"), "{label}");
        assert_eq!(session["metadata"], json!({ "keep": "yes" }), "{label}");
        assert_eq!(
            session["prompt_cache_options"]["ttl"],
            json!("30m"),
            "{label}"
        );
        // The response alone cannot prove "no write": `update_session` would
        // also return the same values for a keep-only patch. The stored row
        // (including `last_activity_at`) is the evidence.
        let after = stored_session(&harness, "agent-noop").await;
        assert_eq!(after.model, before.model, "{label}");
        assert_eq!(after.mcp_tools, before.mcp_tools, "{label}");
        assert_eq!(after.metadata, before.metadata, "{label}");
        assert_eq!(
            after.prompt_cache_options, before.prompt_cache_options,
            "{label}"
        );
        assert_eq!(after.last_activity_at, before.last_activity_at, "{label}");
    }

    let (status, error) = send_raw(
        &harness,
        "/v1/agents/sessions/agent-noop",
        Some("text/plain"),
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{error}");
    assert_eq!(error["error"]["code"], json!("invalid_content_type"));

    // Malformed JSON is a request error, never a silent no-op.
    let (status, error) = send_raw(
        &harness,
        "/v1/agents/sessions/agent-noop",
        Some("application/json"),
        "{",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], json!("invalid_request"));

    let (status, updated) = send_raw(
        &harness,
        "/v1/agents/sessions/agent-noop",
        Some("application/json"),
        r#"{"metadata":{"only":"one"},"agent":{"model":"model-2"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["metadata"], json!({ "only": "one" }));
    assert_eq!(updated["agent"]["model"], json!("model-2"));
    assert_eq!(updated["prompt_cache_options"]["ttl"], json!("30m"));
}

#[tokio::test]
async fn a_null_agent_model_is_rejected_but_null_tools_clear() {
    let harness = harness();

    for (method, path, body) in [
        (
            Method::POST,
            "/v1/agents/sessions",
            json!({ "logicalId": "agent-null-model", "agent": { "model": null } }),
        ),
        (
            Method::POST,
            "/v1/agents/sessions/agent-u",
            json!({ "agent": { "model": null } }),
        ),
    ] {
        let (status, error) = send(&harness.router, method, path, Some(body), Some(TOKEN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {error}");
        assert_eq!(error["error"]["code"], json!("invalid_request"), "{path}");
        assert_eq!(
            error["error"]["details"]["field"],
            json!("agent.model"),
            "{path}"
        );
    }

    // The session used by the update half must exist first.
    let (status, _) = create(
        &harness,
        json!({
            "logicalId": "agent-u",
            "model": "model-keep",
            "agent": { "tools": [{
                "type": "mcp",
                "server_label": "deepwiki",
                "server_url": "https://mcp.example.test/mcp"
            }] }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    // Without this precondition the final `mcp_tools.is_empty()` would pass
    // vacuously if create had dropped the declaration instead of persisting it.
    let before = stored_session(&harness, "agent-u").await;
    assert!(!before.mcp_tools.is_empty(), "{:?}", before.mcp_tools);

    // `agent.tools:null` is the official "clear the declaration" spelling and
    // stays valid.
    let (status, cleared) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-u",
        Some(json!({ "agent": { "tools": null } })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");

    // The 200 alone would also be returned by a keep-only patch; the stored row
    // proves the tools were cleared while the model was left alone.
    let row = stored_session(&harness, "agent-u").await;
    assert!(row.mcp_tools.is_empty(), "{:?}", row.mcp_tools);
    assert_eq!(row.model.as_deref(), Some("model-keep"));
}
