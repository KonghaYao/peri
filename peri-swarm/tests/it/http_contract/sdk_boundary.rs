//! Round trips through the router, including failures that must not reach a store.
use super::*;

const SESSIONS: &str = "/v1/agents/sessions";
const SESSION: &str = "/v1/agents/sessions/sess-validation";

#[tokio::test]
async fn unsupported_or_malformed_controls_fail_before_workspace_creation() {
    let harness = harness();
    for (mut body, field, status) in [
        (
            json!({"stream_options": {}}),
            "stream_options",
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"stream": true, "stream_options": null}),
            "stream_options",
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"stream": true, "stream_options": {"include_obfuscation": 1}}),
            "stream_options.include_obfuscation",
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"stream": true, "stream_options": {"unknown": true}}),
            "stream_options.unknown",
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"spend_control": {"limit": -1}}),
            "spend_control.limit",
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"spend_control": {"limit": 5}}),
            "spend_control.limit",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"review": "required"}),
            "review",
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"access_programs": ["unsupported"]}),
            "access_programs",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"metadata": {"key": "nul\0value"}}),
            "metadata.key",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        body["logicalId"] = json!("sess-validation");
        let (actual, error) = create_session(&harness, body).await;
        assert_eq!(actual, status, "{error}");
        assert_eq!(error["error"]["type"], "invalid_request_error");
        assert_eq!(error["error"]["param"], field, "{error}");
        assert!(harness
            .workspace
            .path()
            .read_dir()
            .unwrap()
            .next()
            .is_none());
    }
}

#[tokio::test]
async fn no_billing_claim_on_create_and_no_unenforced_budget_on_update() {
    let harness = harness();
    let (status, created) = create_session(
        &harness,
        json!({
            "logicalId":"sess-validation", "review":"none", "spend_control":{"limit":null}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created["spend_control"],
        json!({"consumed":null,"limit":null})
    );
    let (status, _, error) = send(
        &harness.router,
        Method::POST,
        SESSION,
        Some(json!({"spend_control": {"limit": 99}, "metadata":{"should":"not apply"}})),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["error"]["param"], "spend_control.limit");
    let (status, _, fetched) = send(
        &harness.router,
        Method::GET,
        SESSION,
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["spend_control"], fetched["spend_control"]);
    assert_eq!(created["metadata"], fetched["metadata"]);
}

#[tokio::test]
async fn method_and_path_rejections_use_the_sdk_envelope() {
    let harness = harness();
    for (method, path, expected) in [
        (Method::PATCH, SESSIONS, StatusCode::METHOD_NOT_ALLOWED),
        (
            Method::GET,
            "/v1/agents/sessions/%FF",
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::GET,
            "/v1/agents/sessions/a/turns/b%00c",
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::GET,
            "/v1/agents/sessions?limit=1&%6cimit=2",
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::GET,
            "/v1/agents/sessions?metadata%5Bk%5D=x%00y",
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::GET,
            "/v1/agents/sessions/a/events?after=9223372036854775808",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, headers, response) =
            send(&harness.router, method, path, None, Some(TOKEN), &[]).await;
        assert_eq!(status, expected, "{path} {response}");
        assert_eq!(headers["x-peri-swarm-contract"], "1");
        assert_eq!(response["error"]["type"], "invalid_request_error");
        assert!(response["error"].get("param").is_some());
    }
}

#[tokio::test]
async fn ambiguous_authorization_idempotency_and_cursor_headers_are_rejected() {
    let harness = harness();
    for (name, first, second, status) in [
        (
            "authorization",
            "Bearer test-deployment-key",
            "Bearer other",
            StatusCode::UNAUTHORIZED,
        ),
        (
            "OpenAI-Beta",
            "agents=v1",
            "agents=v2",
            StatusCode::BAD_REQUEST,
        ),
        ("idempotency-key", "one", "two", StatusCode::BAD_REQUEST),
        ("x-peri-swarm-expect", "1", "2", StatusCode::CONFLICT),
    ] {
        let auth = if name == "authorization" {
            None
        } else {
            Some(TOKEN)
        };
        let (actual, _, error) = send(
            &harness.router,
            Method::POST,
            SESSIONS,
            Some(json!({"logicalId":"sess-validation"})),
            auth,
            &[(name, first), (name, second)],
        )
        .await;
        assert_eq!(actual, status, "{name} {error}");
        let kind = if name == "authorization" {
            "authentication_error"
        } else {
            "invalid_request_error"
        };
        assert_eq!(error["error"]["type"], kind);
        assert!(!error.to_string().contains(TOKEN));
    }
    let (status, _, error) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/a/events",
        None,
        Some(TOKEN),
        &[("Last-Event-ID", "4"), ("Last-Event-ID", "7")],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "conflicting_cursor");
}

#[tokio::test]
async fn malformed_json_never_reflects_body_values_from_deserialization_errors() {
    let harness = harness();
    let (status, error) = create_session(&harness, json!({"stream":"private-value"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["type"], "invalid_request_error");
    assert!(!error.to_string().contains("private-value"));
}

#[tokio::test]
async fn initial_message_event_uses_the_same_turn_and_cursor_contract_as_input() {
    let harness = harness();
    let event = json!({"type":"agent.session.input.message","input":[{"role":"user","content":[
        {"type":"input_text","text":"first"}, {"type":"input_text","text":"second"}
    ]}]});
    let (status, created) = create_session(
        &harness,
        json!({"logicalId":"sess-validation","events":[event]}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    for path in [
        SESSIONS.to_owned(),
        format!("{SESSION}/turns"),
        format!("{SESSION}/items?order=asc&limit=1"),
    ] {
        let (status, _, page) =
            send(&harness.router, Method::GET, &path, None, Some(TOKEN), &[]).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["data"].as_array().unwrap().len(), 1);
        assert_eq!(page["first_id"], page["data"][0]["id"]);
        assert_eq!(page["last_id"], page["first_id"]);
        if path.contains("/items") {
            assert_eq!(page["data"][0]["content"][0]["text"], "first\nsecond");
        }
    }
}

#[tokio::test]
async fn invalid_initial_events_and_expiration_do_not_create_a_workspace() {
    let harness = harness();
    let message = json!({"type":"agent.session.input.message", "input":[{"role":"user","content":[{"type":"input_text","text":"first"}]}]});
    for (body, field, wanted) in [
        (json!({"input":"second", "events":[message]}), "events", 400),
        (json!({"events":[message,message]}), "events", 400),
        (
            json!({"events":[{"type":"agent.session.input.cancel"}]}),
            "events[0].type",
            400,
        ),
        (
            json!({"events":[{"type":"agent.session.input.message", "input":[]}]}),
            "events[0].input",
            400,
        ),
        (json!({"expires_after":null}), "expires_after", 422),
        (
            json!({"expires_after":{"seconds":900}}),
            "expires_after",
            422,
        ),
    ] {
        let (status, error) = create_session(&harness, body).await;
        assert_eq!(status.as_u16(), wanted, "{error}");
        assert_eq!(error["error"]["param"], field, "{error}");
    }
    assert!(harness
        .workspace
        .path()
        .read_dir()
        .unwrap()
        .next()
        .is_none());
    let (status, _, error) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?fleet_id=flt_1",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error["error"]["param"], "fleet_id");
}
