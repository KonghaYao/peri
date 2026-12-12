use super::*;

#[tokio::test]
async fn accepted_input_returns_202_before_the_turn_runs() {
    let deferred = Arc::new(InMemorySwarmService::in_memory(ServiceConfig {
        turn_policy: TurnPolicy::Deferred,
        ..ServiceConfig::default()
    }));
    let (router, _workspace) = harness_with_service(deferred, 15_000);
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
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "hello" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    assert_eq!(value["accepted"], json!(true));
    assert_eq!(value["disposition"], json!("inserted"));
    assert_eq!(
        value["lastItemSeq"],
        json!(1),
        "acceptance persists the receipt and user item but not the reply: {value}"
    );

    // The fake's `Deferred` policy records acceptance and stops: the port no
    // longer exposes execution work to the HTTP layer (P3 D1).
    let (_, _, page) = send(
        &router,
        Method::GET,
        "/v1/agents/sessions/agent-01/items",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(
        page["lastItemSeq"],
        json!(1),
        "no assistant item without an executor: {page}"
    );
}

#[tokio::test]
async fn event_submission_is_idempotent_and_conflicts_are_visible() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;
    let input_id = uuid::Uuid::now_v7().to_string();
    let body = json!({
        "inputId": input_id,
        "kind": "user",
        "mode": "turn",
        "text": "hello"
    });

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(body.clone()),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(value["accepted"], json!(true));
    assert_eq!(value["disposition"], json!("inserted"));
    // user message (acceptance) + fake assistant reply.
    assert_eq!(value["lastItemSeq"], json!(2));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(body),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(value["disposition"], json!("existing"));
    assert_eq!(value["lastItemSeq"], json!(2));

    let (status, _, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-01/items?order=asc",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        2,
        "a replayed inputId must not duplicate the user frame"
    );
    assert_eq!(items[0]["seq"], json!(1));
    assert_eq!(items[0]["kind"], json!("message"));
    assert_eq!(items[0]["payload"]["role"], json!("user"));
    assert_eq!(items[0]["payload"]["text"], json!("hello"));
    assert_eq!(items[0]["payload"]["inputId"], json!(input_id));
    assert_eq!(items[0]["id"], items[0]["itemId"]);
    assert_eq!(items[0]["itemId"], json!(format!("itim_input_{input_id}")));
    assert_eq!(items[1]["seq"], json!(2));
    assert_eq!(items[1]["payload"]["text"], json!("fake-echo: hello"));
    assert_eq!(page["lastItemSeq"], json!(2));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": input_id, "text": "different" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], json!("input_conflict"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "text": "missing id" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("invalid_input"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "   " })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("empty_input"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "attachments": [{ "type": "image", "url": "https://example.invalid/x" }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("invalid_input"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "text": "hello",
            "unexpected": true
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("unknown_field"));
}

/// The fake records `openai_hosted` without contacting the sandbox service, so
/// this exercises the same item path the actor uses for hosted sessions.
#[tokio::test]
async fn hosted_session_items_carry_user_and_assistant_frames() {
    let harness = harness();
    let (status, created) = create_session(
        &harness,
        json!({
            "logicalId": "agent-hosted",
            "environment": { "type": "openai_hosted" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["environment"]["type"], json!("openai_hosted"));

    let input_id = uuid::Uuid::now_v7().to_string();
    let (status, _, ack) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-hosted/events",
        Some(json!({
            "inputId": input_id,
            "kind": "user",
            "mode": "turn",
            "text": "hosted hello"
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{ack}");
    assert_eq!(ack["lastItemSeq"], json!(2));

    let (status, _, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-hosted/items?order=asc",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(
        items
            .iter()
            .map(|item| item["seq"].as_u64().expect("seq"))
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(items[0]["payload"]["role"], json!("user"));
    assert_eq!(items[0]["payload"]["text"], json!("hosted hello"));
    assert_eq!(items[0]["itemId"], json!(format!("itim_input_{input_id}")));
    assert_eq!(
        items[1]["payload"]["text"],
        json!("fake-echo: hosted hello")
    );
    assert_eq!(page["lastItemSeq"], json!(2));
    assert_eq!(page["hasMore"], json!(false));
}

#[tokio::test]
async fn idempotency_key_header_can_supply_the_input_id() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;
    let input_id = uuid::Uuid::now_v7().to_string();

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "text": "via header" })),
        Some(TOKEN),
        &[("idempotency-key", input_id.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    assert_eq!(value["inputId"], json!(input_id));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "x" })),
        Some(TOKEN),
        &[("idempotency-key", input_id.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("invalid_input"));
}

#[tokio::test]
async fn official_events_envelope_is_accepted_with_an_idempotency_key() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;
    let input_id = uuid::Uuid::now_v7().to_string();
    let body = json!({
        "events": [{
            "type": "agent.session.input.message",
            "input": [{
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "hello" },
                    { "type": "input_text", "text": "official sdk" }
                ]
            }]
        }]
    });

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(body.clone()),
        Some(TOKEN),
        &[("idempotency-key", input_id.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    assert_eq!(value["accepted"], json!(true));
    assert_eq!(value["disposition"], json!("inserted"));
    assert_eq!(value["inputId"], json!(input_id));

    let (status, _, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-01/items?order=asc",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "{page}");
    assert_eq!(items[0]["payload"]["role"], json!("user"));
    assert_eq!(items[0]["payload"]["text"], json!("hello\nofficial sdk"));
    assert_eq!(items[0]["payload"]["inputId"], json!(input_id));
    assert_eq!(items[0]["itemId"], json!(format!("itim_input_{input_id}")));
    assert_eq!(
        items[1]["payload"]["text"],
        json!("fake-echo: hello\nofficial sdk")
    );

    let (status, _, replay) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(body),
        Some(TOKEN),
        &[("idempotency-key", input_id.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
    assert_eq!(replay["disposition"], json!("existing"));
    assert_eq!(replay["lastItemSeq"], json!(2));
}

#[tokio::test]
async fn official_events_envelope_without_a_key_generates_an_input_id() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "events": [{
                "type": "agent.session.input.message",
                "input": [{
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "no key" }]
                }]
            }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    let generated = value["inputId"].as_str().expect("generated inputId");
    assert_eq!(
        uuid::Uuid::parse_str(generated)
            .expect("generated inputId is a UUID")
            .get_version_num(),
        7,
        "the compatibility carve-out generates a UUIDv7"
    );

    let (status, _, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-01/items?order=asc",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(items[0]["payload"]["text"], json!("no key"));
    assert_eq!(items[0]["payload"]["inputId"], json!(generated));
}

#[tokio::test]
async fn official_events_envelope_rejects_unknown_event_types() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;

    for kind in ["tool_result", "computer_use_approval_request_result"] {
        let (status, _, value) = send(
            &harness.router,
            Method::POST,
            "/v1/agents/sessions/agent-01/events",
            Some(json!({"events": [{"type": format!("agent.session.input.{kind}") }]})),
            Some(TOKEN),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {value}");
        assert_eq!(value["error"]["code"], "invalid_input");
        assert_eq!(value["error"]["details"]["field"], "events[0].type");
    }
}

#[tokio::test]
async fn turn_in_progress_suggests_steer() {
    let manual = Arc::new(InMemorySwarmService::in_memory(ServiceConfig {
        turn_policy: peri_swarm::service::TurnPolicy::Manual,
        ..ServiceConfig::default()
    }));
    let (router, _workspace) = harness_with_service(manual, 15_000);
    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");

    let first = uuid::Uuid::now_v7().to_string();
    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": first, "text": "long" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");

    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "next" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], json!("turn_in_progress"));
    assert_eq!(value["error"]["details"]["suggest"], json!("steer"));

    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "mode": "steer",
            "text": "adjust"
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
}

#[tokio::test]
async fn unknown_agent_is_404_on_events_and_items() {
    let harness = harness();
    for uri in [
        "/v1/agents/sessions/missing/items",
        "/v1/agents/sessions/missing/events",
    ] {
        let method = Method::GET;
        let (status, _, value) = send(&harness.router, method, uri, None, Some(TOKEN), &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(value["error"]["code"], json!("unknown_agent"), "{uri}");
    }

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/missing/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "text": "hello"
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], json!("unknown_agent"));
}
