use super::*;

#[tokio::test]
async fn create_attach_distinguishes_omitted_and_explicit_identity_fields() {
    let harness = harness();
    let (status, created) = create(
        &harness,
        json!({
            "logicalId": "agent-attach",
            "metadata": { "team": "alpha" },
            "prompt_cache_options": { "ttl": "12h" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    // Omission keeps the stored identity: an attach without metadata or prompt
    // cache options is not a conflict (`design §4.1`).
    let (status, attached) = create(&harness, json!({ "logicalId": "agent-attach" })).await;
    assert_eq!(status, StatusCode::OK, "{attached}");
    assert_eq!(attached["created"], json!(false));
    assert_eq!(attached["metadata"], json!({ "team": "alpha" }));
    assert_eq!(attached["prompt_cache_options"]["ttl"], json!("12h"));

    // An explicit value equal to the stored one is accepted.
    let (status, same) = create(
        &harness,
        json!({
            "logicalId": "agent-attach",
            "metadata": { "team": "alpha" },
            "prompt_cache_options": { "ttl": "12h" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{same}");

    // A different explicit value conflicts: `{}` is the explicit default
    // `30m`, and `null` asserts "unset", against a stored `12h`.
    for body in [
        json!({ "logicalId": "agent-attach", "metadata": { "team": "beta" } }),
        json!({ "logicalId": "agent-attach", "metadata": {} }),
        json!({ "logicalId": "agent-attach", "metadata": null }),
        json!({ "logicalId": "agent-attach", "prompt_cache_options": {} }),
        json!({ "logicalId": "agent-attach", "prompt_cache_options": { "ttl": "30m" } }),
        json!({ "logicalId": "agent-attach", "prompt_cache_options": null }),
    ] {
        let (status, error) = create(&harness, body.clone()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}: {error}");
        assert_eq!(error["error"]["code"], json!("identity_conflict"), "{body}");
    }

    // The refusals did not mutate the row.
    let (status, read) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-attach",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["metadata"], json!({ "team": "alpha" }));
    assert_eq!(read["prompt_cache_options"]["ttl"], json!("12h"));

    // `null` still matches a session with no prompt cache value; `{}` no longer
    // does, because it means the official default `30m`.
    let (status, _) = create(&harness, json!({ "logicalId": "agent-empty" })).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, empty) = create(
        &harness,
        json!({
            "logicalId": "agent-empty",
            "metadata": {},
            "prompt_cache_options": null
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["metadata"], json!({}));
    assert_eq!(empty["prompt_cache_options"], json!(null));

    let (status, error) = create(
        &harness,
        json!({ "logicalId": "agent-empty", "prompt_cache_options": {} }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], json!("identity_conflict"));

    // Two `{}` creates agree on the resolved default.
    let (status, _) = create(
        &harness,
        json!({ "logicalId": "agent-empty-default", "prompt_cache_options": {} }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, same_default) = create(
        &harness,
        json!({ "logicalId": "agent-empty-default", "prompt_cache_options": {} }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{same_default}");
    assert_eq!(
        same_default["prompt_cache_options"],
        json!({ "ttl": "30m" })
    );
}

#[tokio::test]
async fn update_and_delete_are_refused_while_a_turn_is_open() {
    let harness = harness_with(TurnPolicy::Manual);
    create(&harness, json!({ "logicalId": "agent-run" })).await;
    let (status, accepted) = submit(&harness, "agent-run", 1, "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");

    let (status, error) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-run",
        Some(json!({ "metadata": { "a": "b" } })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], json!("turn_in_progress"));
    assert_eq!(
        error["error"]["details"],
        json!({
            "suggest": "cancel", "event": "agent.session.input.cancel",
            "endpoint": "POST /v1/agents/sessions/agent-run/events",
        })
    );
    assert!(!error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("steer"));

    let (status, error) = send(
        &harness.router,
        Method::DELETE,
        "/v1/agents/sessions/agent-run",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], json!("turn_in_progress"));
    assert_eq!(
        error["error"]["details"],
        json!({
            "suggest": "cancel", "event": "agent.session.input.cancel",
            "endpoint": "POST /v1/agents/sessions/agent-run/events",
        })
    );
    assert!(!error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("steer"));
}

#[tokio::test]
async fn empty_object_update_is_a_noop_while_a_turn_is_open() {
    let harness = harness_with(TurnPolicy::Manual);
    create(&harness, json!({ "logicalId": "agent-open-noop" })).await;
    let (status, accepted) = submit(&harness, "agent-open-noop", 11, "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let before = stored_session(&harness, "agent-open-noop").await;

    // The official SDK's default `update(id)` sends `{}`; it must not run the
    // in-flight admission or write `last_activity_at`.
    for (label, content_type, body) in [
        ("JSON empty object", Some("application/json"), "{}"),
        ("no body", None, ""),
        ("JSON null", Some("application/json"), "null"),
    ] {
        let (status, session) = send_raw(
            &harness,
            "/v1/agents/sessions/agent-open-noop",
            content_type,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label}: {session}");
        assert_eq!(session["id"], json!("agent-open-noop"), "{label}");
        assert_eq!(session["status"], json!("in_progress"), "{label}");

        let after = stored_session(&harness, "agent-open-noop").await;
        assert_eq!(
            after.last_activity_at, before.last_activity_at,
            "{label} must not write the row"
        );
        assert_eq!(after.state, before.state, "{label}");
    }
}

// ── delete ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn delete_cascades_rows_and_recreate_starts_clean() {
    let harness = harness();
    let (status, created) = create(&harness, json!({ "logicalId": "agent-del" })).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let first_root = created["rootSessionId"]
        .as_str()
        .expect("root id")
        .to_owned();
    let (status, _) = submit(&harness, "agent-del", 7, "first").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let first_turn = turn_id(7);
    assert!(harness
        .store
        .swarm_get_turn("agent-del", &first_turn)
        .await
        .expect("turn")
        .is_some());
    assert!(harness
        .store
        .swarm_get_input("agent-del", &input_id(7))
        .await
        .expect("input")
        .is_some());

    let (status, deleted) = send(
        &harness.router,
        Method::DELETE,
        "/v1/agents/sessions/agent-del",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["id"], json!("agent-del"));
    assert_eq!(deleted["object"], json!("agent.session.deleted"));
    assert_eq!(deleted["deleted"], json!(true));

    for path in [
        "/v1/agents/sessions/agent-del",
        "/v1/agents/sessions/agent-del/items",
        "/v1/agents/sessions/agent-del/turns",
        "/v1/agents/sessions/agent-del/turns/turn_input_0192f0c5-0000-7000-8000-000000000007",
    ] {
        let (status, error) = send(&harness.router, Method::GET, path, None, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {error}");
        assert_eq!(error["error"]["code"], json!("unknown_agent"), "{path}");
    }
    let (status, error) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-del/events",
        Some(json!({ "inputId": input_id(8), "text": "after delete" })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");

    assert!(harness
        .store
        .swarm_get_session("agent-del")
        .await
        .expect("session")
        .is_none());
    assert_eq!(
        harness
            .store
            .swarm_last_seq("agent-del")
            .await
            .expect("seq"),
        0
    );
    assert!(harness
        .store
        .swarm_get_turn("agent-del", &first_turn)
        .await
        .expect("turn")
        .is_none());
    assert!(harness
        .store
        .swarm_get_input("agent-del", &input_id(7))
        .await
        .expect("input")
        .is_none());

    // Same logicalId, clean state: new root id, no items, no old turn.
    let (status, recreated) = create(&harness, json!({ "logicalId": "agent-del" })).await;
    assert_eq!(status, StatusCode::CREATED, "{recreated}");
    assert_eq!(recreated["created"], json!(true));
    let second_root = recreated["rootSessionId"]
        .as_str()
        .expect("root id")
        .to_owned();
    assert_ne!(first_root, second_root);

    let (status, items) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-del/items",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(items["items"].as_array().expect("items").is_empty());
    assert_eq!(items["lastItemSeq"], json!(0));

    let (status, turns) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-del/turns",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{turns}");
    assert!(turns["data"].as_array().expect("data").is_empty());
    assert_eq!(turns["has_more"], json!(false));

    let (status, error) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions/agent-del/turns/{first_turn}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
}

// ── turns ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn turns_list_is_desc_by_default_and_after_is_exclusive() {
    let harness = harness();
    create(&harness, json!({ "logicalId": "agent-t" })).await;
    for index in 1..=3 {
        let (status, accepted) = submit(&harness, "agent-t", index, &format!("turn {index}")).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    }

    let (status, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-t/turns",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["object"], json!("list"));
    assert_eq!(page["has_more"], json!(false));
    assert_eq!(page["hasMore"], json!(false));
    let ids: Vec<&str> = page["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|turn| turn["id"].as_str().expect("id"))
        .collect();
    let expected_desc = vec![turn_id(3), turn_id(2), turn_id(1)];
    assert_eq!(ids, expected_desc, "default order is desc");
    for turn in page["data"].as_array().expect("data") {
        assert_eq!(turn["object"], json!("agent.session.turn"));
        assert_eq!(turn["agent_id"], json!("root"));
        assert_eq!(turn["session_id"], json!("agent-t"));
        assert_eq!(turn["status"], json!("completed"));
        assert_eq!(turn["usage"], json!(null));
        assert_eq!(turn["subagent_id"], json!(null));
        assert_eq!(turn["error"], json!(null));
        assert!(turn["created_at"].as_i64().is_some());
        assert!(turn["started_at"].as_i64().is_some());
        assert!(turn["completed_at"].as_i64().is_some());
    }

    let (status, asc) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-t/turns?order=asc",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let asc_ids: Vec<&str> = asc["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|turn| turn["id"].as_str().expect("id"))
        .collect();
    assert_eq!(
        asc_ids,
        vec![turn_id(1), turn_id(2), turn_id(3)],
        "asc follows creation order"
    );

    let (status, first_page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-t/turns?limit=2",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first_page["data"].as_array().expect("data").len(), 2);
    assert_eq!(first_page["has_more"], json!(true));
    assert_eq!(first_page["nextCursor"], json!(turn_id(2)));

    let (status, second_page) = send(
        &harness.router,
        Method::GET,
        &format!(
            "/v1/agents/sessions/agent-t/turns?limit=2&after={}",
            turn_id(2)
        ),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second_page["data"].as_array().expect("data").len(), 1);
    assert_eq!(second_page["data"][0]["id"], json!(turn_id(1)));
    assert_eq!(second_page["has_more"], json!(false));

    let (status, error) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-t/turns?after=turn_nope",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], json!("invalid_query"));

    let (status, error) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-t/turns?cursor=abc",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], json!("invalid_query"));
}

#[tokio::test]
async fn turn_retrieve_is_session_scoped() {
    let harness = harness();
    create(&harness, json!({ "logicalId": "agent-r1" })).await;
    create(&harness, json!({ "logicalId": "agent-r2" })).await;
    submit(&harness, "agent-r1", 5, "hello").await;

    let path = format!("/v1/agents/sessions/agent-r1/turns/{}", turn_id(5));
    let (status, turn) = send(&harness.router, Method::GET, &path, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{turn}");
    assert_eq!(turn["id"], json!(turn_id(5)));
    assert_eq!(turn["session_id"], json!("agent-r1"));
    assert_eq!(turn["status"], json!("completed"));

    let (status, error) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions/agent-r2/turns/{}", turn_id(5)),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));
    assert_eq!(error["error"]["details"]["turnId"], json!(turn_id(5)));

    let (status, error) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions/agent-r2/turns/{}/items", turn_id(5)),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error"]["code"], json!("unknown_agent"));
}

#[tokio::test]
async fn turn_items_page_only_visible_members_in_the_requested_order() {
    let harness = harness();
    create(&harness, json!({ "logicalId": "agent-scoped" })).await;
    for index in 1..=3 {
        let (status, _) = submit(&harness, "agent-scoped", index, &format!("input {index}")).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    let path = format!(
        "/v1/agents/sessions/agent-scoped/turns/{}/items",
        turn_id(2)
    );
    let (status, page) = send(&harness.router, Method::GET, &path, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["object"], "list");
    assert_eq!(page["has_more"], false);
    assert_eq!(page["first_id"], page["data"][0]["id"]);
    assert_eq!(page["last_id"], page["data"][1]["id"]);
    assert_eq!(page["data"][0]["role"], "assistant");
    assert_eq!(page["data"][1]["role"], "user");
    assert_eq!(page["data"][1]["content"][0]["text"], "input 2");
    let items = page["data"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item["turn_id"] == turn_id(2)));
    assert!(page.get("items").is_none());
    assert!(page.get("lastItemSeq").is_none());

    for (order, first, second) in [("asc", 1, 0), ("desc", 0, 1)] {
        let mut uri = format!("{path}?limit=1&order={order}");
        for (index, has_more) in [(first, true), (second, false)] {
            let (status, next) = send(&harness.router, Method::GET, &uri, None, Some(TOKEN)).await;
            assert_eq!(status, StatusCode::OK, "{next}");
            assert_eq!(next["data"], json!([items[index]]));
            assert_eq!(next["has_more"], has_more);
            assert_eq!(next["first_id"], next["last_id"]);
            uri = format!(
                "{path}?limit=1&order={order}&after={}",
                next["last_id"].as_str().unwrap()
            );
        }
        let (status, empty) = send(&harness.router, Method::GET, &uri, None, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            empty,
            json!({
                "object": "list", "data": [], "has_more": false, "first_id": null, "last_id": null
            })
        );
    }

    let other = format!("after=itim_input_{}", input_id(1));
    for query in [
        other.as_str(),
        "limit=0",
        "limit=101",
        "afterSeq=0",
        "order=up",
        "limit=1&limit=1",
    ] {
        let (status, error) = send(
            &harness.router,
            Method::GET,
            &format!("{path}?{query}"),
            None,
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {error}");
        assert_eq!(error["error"]["code"], "invalid_query");
    }
}
