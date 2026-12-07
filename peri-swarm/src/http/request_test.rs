use axum::http::{HeaderMap, HeaderValue};
use serde_json::{json, Value};

use super::{resolve_tools, resolve_tools_value, CreateSessionBody, SubmitEventBody};
use crate::domain::{
    ErrorCode, ErrorKind, InputKind, InputMode, InputSubmission, ItemOrder, LogicalId, SwarmError,
};

fn session_id() -> LogicalId {
    LogicalId::parse("agent-01").expect("test session id")
}

fn resolve_submission(
    body: SubmitEventBody,
    headers: &HeaderMap,
) -> Result<InputSubmission, SwarmError> {
    super::resolve_submission(&session_id(), body, headers)
}

fn resolve_event(
    body: SubmitEventBody,
    headers: &HeaderMap,
) -> Result<super::SubmitEvent, SwarmError> {
    super::resolve_event(&session_id(), body, headers)
}

fn body(value: serde_json::Value) -> CreateSessionBody {
    serde_json::from_value(value).expect("create body")
}

fn event_body(value: serde_json::Value) -> SubmitEventBody {
    serde_json::from_value(value).expect("event body")
}

fn idempotency_headers(key: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        "idempotency-key",
        HeaderValue::from_str(key).expect("idempotency header"),
    );
    headers
}

fn official_envelope(content: serde_json::Value) -> serde_json::Value {
    json!({
        "events": [{
            "type": "agent.session.input.message",
            "input": [{ "role": "user", "content": content }]
        }]
    })
}

fn field(error: &crate::domain::SwarmError) -> String {
    error.details()["field"]
        .as_str()
        .expect("field path")
        .to_owned()
}

#[test]
fn official_mcp_shape_is_accepted_at_the_agent_position() {
    let tools = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "agent": {
            "tools": [{
                "type": "mcp",
                "server_label": "deepwiki",
                "server_url": "https://mcp.example.test/mcp",
                "headers": { "Authorization": "Bearer caller-token" },
                "require_approval": "never",
                "allowed_tools": ["read_wiki_structure"],
                "defer_loading": true
            }]
        }
    })))
    .expect("tools");

    assert_eq!(tools.len(), 1);
    let tool = &tools[0];
    assert_eq!(tool.server_label, "deepwiki");
    assert_eq!(tool.server_url, "https://mcp.example.test/mcp");
    assert_eq!(tool.headers.len(), 1);
    assert_eq!(tool.headers[0].name, "Authorization");
    assert_eq!(tool.headers[0].value, "Bearer caller-token");
    assert_eq!(tool.require_approval, Some(json!("never")));
    assert_eq!(tool.allowed_tools, Some(json!(["read_wiki_structure"])));
    assert_eq!(tool.extra["defer_loading"], json!(true));
}

#[test]
fn official_transport_shape_maps_onto_the_flat_spec() {
    let tools = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "agent": {
            "tools": [{
                "type": "mcp",
                "server_label": "get-time",
                "transport": {
                    "type": "http",
                    "server_url": "https://mcp.example.test/mcp",
                    "headers": { "X-Trace": "abc" },
                    "authorization": "caller-token"
                },
                "allowed_tools": ["get_time"]
            }]
        }
    })))
    .expect("official transport");

    let tool = &tools[0];
    assert_eq!(tool.server_label, "get-time");
    assert_eq!(tool.server_url, "https://mcp.example.test/mcp");
    assert_eq!(
        tool.headers
            .iter()
            .map(|header| (header.name.as_str(), header.value.as_str()))
            .collect::<Vec<_>>(),
        vec![("Authorization", "Bearer caller-token"), ("X-Trace", "abc"),],
        "authorization 补成 Bearer 头，headers 参与同一规范化排序"
    );
    assert_eq!(tool.allowed_tools, Some(json!(["get_time"])));
    assert!(
        !tool.extra.contains_key("transport"),
        "transport 已被解析，不再落进 extra"
    );
}

#[test]
fn an_explicit_authorization_header_wins_over_transport_authorization() {
    let tools = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [{
            "type": "mcp",
            "server_label": "get-time",
            "transport": {
                "type": "http",
                "server_url": "https://mcp.example.test/mcp",
                "headers": { "authorization": "Bearer explicit" },
                "authorization": "ignored"
            }
        }]
    })))
    .expect("transport");

    assert_eq!(tools[0].headers.len(), 1);
    assert_eq!(tools[0].headers[0].name, "authorization");
    assert_eq!(tools[0].headers[0].value, "Bearer explicit");
}

#[test]
fn transport_authorization_only_gains_a_missing_bearer_scheme() {
    for (authorization, expected) in [
        ("token", "Bearer token"),
        ("Bearer token", "Bearer token"),
        ("Basic abc", "Basic abc"),
        ("bearer token", "bearer token"),
    ] {
        let tools = resolve_tools(&body(json!({
            "logicalId": "agent-01",
            "tools": [{
                "type": "mcp",
                "server_label": "get-time",
                "transport": {
                    "type": "http",
                    "server_url": "https://mcp.example.test/mcp",
                    "authorization": authorization
                }
            }]
        })))
        .expect("transport");

        let authorization_headers = tools[0]
            .headers
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case("authorization"))
            .collect::<Vec<_>>();
        assert_eq!(
            authorization_headers.len(),
            1,
            "authorization 只能产生一条头：{authorization}"
        );
        assert_eq!(authorization_headers[0].value, expected, "{authorization}");
        assert!(
            !authorization_headers[0].value.contains("Bearer Bearer"),
            "不应重复 Bearer 前缀：{authorization}"
        );
    }
}

#[test]
fn an_empty_transport_authorization_is_rejected() {
    for authorization in ["", "   "] {
        let error = resolve_tools(&body(json!({
            "logicalId": "agent-01",
            "tools": [{
                "type": "mcp",
                "server_label": "get-time",
                "transport": {
                    "type": "http",
                    "server_url": "https://mcp.example.test/mcp",
                    "authorization": authorization
                }
            }]
        })))
        .expect_err("empty authorization");

        assert_eq!(error.code(), ErrorCode::InvalidInput, "{error:?}");
        assert_eq!(field(&error), "tools[0].transport.authorization");
        assert!(
            error.message().contains("empty"),
            "理由应写明不能为空：{}",
            error.message()
        );
    }
}

#[test]
fn flat_and_transport_server_urls_must_agree() {
    let accepted = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [{
            "type": "mcp",
            "server_label": "get-time",
            "server_url": "https://mcp.example.test/mcp",
            "transport": {
                "type": "http",
                "server_url": "https://mcp.example.test/mcp"
            }
        }]
    })))
    .expect("same URL in both shapes");
    assert_eq!(accepted[0].server_url, "https://mcp.example.test/mcp");

    let error = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "agent": {
            "tools": [{
                "type": "mcp",
                "server_label": "get-time",
                "server_url": "https://legacy.example.test/mcp",
                "transport": {
                    "type": "http",
                    "server_url": "https://mcp.example.test/mcp"
                }
            }]
        }
    })))
    .expect_err("disagreeing URLs");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "agent.tools[0].transport");
}

#[test]
fn stdio_and_unknown_transports_are_a_stated_gap() {
    for (transport, expected) in [
        (
            json!({ "type": "stdio", "command": "uvx", "cwd": "/tmp" }),
            "stdio",
        ),
        (
            json!({ "type": "sse", "server_url": "https://mcp.test" }),
            "sse",
        ),
    ] {
        let error = resolve_tools(&body(json!({
            "logicalId": "agent-01",
            "tools": [{
                "type": "mcp",
                "server_label": "get-time",
                "transport": transport
            }]
        })))
        .expect_err("unsupported transport");
        assert_eq!(error.code(), ErrorCode::UnsupportedTool, "{error:?}");
        assert_eq!(error.kind(), ErrorKind::Unprocessable);
        assert_eq!(field(&error), "tools[0].transport.type");
        assert_eq!(error.details()["value"], json!(expected));
        assert_eq!(error.details()["supported"], json!(["http"]));
    }
}

#[test]
fn a_malformed_transport_reports_its_nested_path() {
    for (transport, expected) in [
        (json!("http"), "tools[0].transport"),
        (
            json!({ "server_url": "https://mcp.test" }),
            "tools[0].transport.type",
        ),
        (json!({ "type": 7 }), "tools[0].transport.type"),
        (json!({ "type": "http" }), "tools[0].transport.server_url"),
        (
            json!({ "type": "http", "server_url": "" }),
            "tools[0].transport.server_url",
        ),
        (
            json!({
                "type": "http",
                "server_url": "https://mcp.test",
                "headers": "X-Trace: abc"
            }),
            "tools[0].transport.headers",
        ),
        (
            json!({
                "type": "http",
                "server_url": "https://mcp.test",
                "authorization": 7
            }),
            "tools[0].transport.authorization",
        ),
    ] {
        let error = resolve_tools(&body(json!({
            "logicalId": "agent-01",
            "tools": [{
                "type": "mcp",
                "server_label": "get-time",
                "transport": transport
            }]
        })))
        .expect_err("malformed transport");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{error:?}");
        assert_eq!(field(&error), expected);
    }
}

#[test]
fn sessions_update_tools_accept_the_official_transport_shape() {
    let tools = resolve_tools_value(
        &json!([{
            "type": "mcp",
            "server_label": "get-time",
            "transport": {
                "type": "http",
                "server_url": "https://mcp.example.test/mcp",
                "authorization": "caller-token"
            },
            "allowed_tools": ["get_time"]
        }]),
        "agent.tools",
    )
    .expect("update tools");

    assert_eq!(tools[0].server_url, "https://mcp.example.test/mcp");
    assert_eq!(tools[0].headers[0].name, "Authorization");
    assert_eq!(tools[0].headers[0].value, "Bearer caller-token");
    assert_eq!(tools[0].allowed_tools, Some(json!(["get_time"])));
}

#[test]
fn multiple_tools_and_array_headers_keep_every_declaration() {
    let tools = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [
            {
                "type": "mcp",
                "server_label": "first",
                "server_url": "http://127.0.0.1:9001/mcp",
                "headers": [
                    { "name": "X-B", "value": "2" },
                    { "name": "X-A", "value": "1" },
                    { "name": "X-B", "value": "3" }
                ]
            },
            {
                "type": "mcp",
                "server_label": "second",
                "server_url": "http://127.0.0.1:9002/mcp",
                "require_approval": { "always": { "tool_names": ["write"] } },
                "allowed_tools": { "tool_names": ["read"], "read_only": false }
            }
        ]
    })))
    .expect("tools");

    assert_eq!(tools.len(), 2);
    assert_eq!(
        tools[0]
            .headers
            .iter()
            .map(|header| (header.name.as_str(), header.value.as_str()))
            .collect::<Vec<_>>(),
        vec![("X-A", "1"), ("X-B", "2"), ("X-B", "3")],
        "数组形式按名称稳定排序，重名保持相对顺序"
    );
    assert_eq!(
        tools[1].require_approval,
        Some(json!({ "always": { "tool_names": ["write"] } })),
        "对象形式的 require_approval 原样保留"
    );
    assert_eq!(
        tools[1].allowed_tools,
        Some(json!({ "tool_names": ["read"], "read_only": false })),
        "受支持的 allowed_tools 形状原样保存（不含 read_only: true）"
    );
}

#[test]
fn object_and_array_headers_normalize_to_the_same_declaration() {
    let object_form = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [{
            "type": "mcp",
            "server_label": "same",
            "server_url": "https://mcp.example.test/mcp",
            "headers": { "X-B": "2", "X-A": "1" }
        }]
    })))
    .expect("object headers");
    let array_form = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [{
            "type": "mcp",
            "server_label": "same",
            "server_url": "https://mcp.example.test/mcp",
            "headers": [
                { "name": "X-A", "value": "1" },
                { "name": "X-B", "value": "2" }
            ]
        }]
    })))
    .expect("array headers");

    assert_eq!(object_form, array_form);
}

#[test]
fn flat_and_nested_tools_merge_and_disagree_visibly() {
    let declaration = json!([{
        "type": "mcp",
        "server_label": "flat",
        "server_url": "https://mcp.example.test/mcp"
    }]);
    assert_eq!(
        resolve_tools(&body(json!({
            "logicalId": "agent-01",
            "tools": declaration.clone(),
            "agent": { "tools": declaration.clone() }
        })))
        .expect("same declaration"),
        resolve_tools(&body(
            json!({ "logicalId": "agent-01", "tools": declaration })
        ))
        .expect("flat declaration")
    );

    let error = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [{
            "type": "mcp",
            "server_label": "flat",
            "server_url": "https://mcp.example.test/mcp"
        }],
        "agent": {
            "tools": [{
                "type": "mcp",
                "server_label": "nested",
                "server_url": "https://mcp.example.test/mcp"
            }]
        }
    })))
    .expect_err("disagreement");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "tools");
}

#[test]
fn a_create_without_tools_declares_nothing() {
    assert!(resolve_tools(&body(json!({ "logicalId": "agent-01" })))
        .unwrap()
        .is_empty());
    assert!(resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [],
        "agent": { "tools": [] }
    })))
    .unwrap()
    .is_empty());
    assert!(resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": null
    })))
    .unwrap()
    .is_empty());
}

#[test]
fn tools_must_be_an_array_at_either_position() {
    let error = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": { "type": "mcp" }
    })))
    .expect_err("non-array tools");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "tools");

    let error = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "agent": { "tools": "mcp" }
    })))
    .expect_err("non-array agent.tools");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "agent.tools");
}

#[test]
fn malformed_tool_shapes_report_their_field_path() {
    for (entry, expected) in [
        (json!("not-an-object"), "agent.tools[0]"),
        (
            json!({ "server_label": "x", "server_url": "https://mcp.test" }),
            "agent.tools[0].type",
        ),
        (
            json!({ "type": 7, "server_label": "x", "server_url": "https://mcp.test" }),
            "agent.tools[0].type",
        ),
        (
            json!({ "type": "mcp", "server_url": "https://mcp.test" }),
            "agent.tools[0].server_label",
        ),
        (
            json!({ "type": "mcp", "server_label": "x" }),
            "agent.tools[0].server_url",
        ),
        (
            json!({
                "type": "mcp",
                "server_label": "x",
                "server_url": "https://mcp.test",
                "headers": "Authorization: Bearer x"
            }),
            "agent.tools[0].headers",
        ),
        (
            json!({
                "type": "mcp",
                "server_label": "x",
                "server_url": "https://mcp.test",
                "headers": [{ "name": "X" }]
            }),
            "agent.tools[0].headers[0].value",
        ),
        (
            json!({
                "type": "mcp",
                "server_label": "x",
                "server_url": "https://mcp.test",
                "require_approval": 3
            }),
            "agent.tools[0].require_approval",
        ),
        (
            json!({
                "type": "mcp",
                "server_label": "x",
                "server_url": "https://mcp.test",
                "allowed_tools": "read"
            }),
            "agent.tools[0].allowed_tools",
        ),
        // `defer_loading` 是 Peri 扩展：非布尔（含 `null`）一律 400，字段精确到条目。
        (
            json!({
                "type": "mcp",
                "server_label": "x",
                "server_url": "https://mcp.test",
                "defer_loading": null
            }),
            "agent.tools[0].defer_loading",
        ),
        (
            json!({
                "type": "mcp",
                "server_label": "x",
                "server_url": "https://mcp.test",
                "defer_loading": "false"
            }),
            "agent.tools[0].defer_loading",
        ),
        (
            json!({
                "type": "mcp",
                "server_label": "x",
                "server_url": "https://mcp.test",
                "defer_loading": 0
            }),
            "agent.tools[0].defer_loading",
        ),
        (
            json!({
                "type": "mcp",
                "server_label": "x",
                "server_url": "https://mcp.test",
                "defer_loading": {"direct": true}
            }),
            "agent.tools[0].defer_loading",
        ),
    ] {
        let error = resolve_tools(&body(json!({
            "logicalId": "agent-01",
            "agent": { "tools": [entry] }
        })))
        .expect_err("malformed tool");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{error:?}");
        assert_eq!(field(&error), expected);
    }
}

#[test]
fn a_non_mcp_tool_is_reported_as_an_implementation_gap() {
    let error = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [{ "type": "function", "name": "run" }]
    })))
    .expect_err("non-mcp tool");

    assert_eq!(error.code(), ErrorCode::UnsupportedTool);
    assert_eq!(error.kind(), ErrorKind::Unprocessable);
    assert_eq!(field(&error), "tools[0].type");
    assert_eq!(error.details()["received"], json!("function"));
    assert_eq!(error.details()["supported"], json!(["mcp"]));
}

#[test]
fn defer_loading_booleans_are_accepted_and_kept_verbatim_in_extra() {
    for (position, expected) in [
        (
            json!({"tools": [{
                "type": "mcp",
                "server_label": "alpha",
                "server_url": "https://mcp.example.test/mcp",
                "defer_loading": false
            }]}),
            false,
        ),
        (
            json!({"agent": {"tools": [{
                "type": "mcp",
                "server_label": "alpha",
                "server_url": "https://mcp.example.test/mcp",
                "defer_loading": true
            }]}}),
            true,
        ),
    ] {
        let mut payload = json!({"logicalId": "agent-01"});
        for (key, value) in position.as_object().expect("object") {
            payload[key] = value.clone();
        }
        let tools = resolve_tools(&body(payload)).expect("defer_loading booleans are valid");
        assert_eq!(
            tools[0].extra["defer_loading"],
            json!(expected),
            "canonical JSON 形状不变：值原样保留在 extra"
        );
    }
}

#[test]
fn defer_loading_is_validated_under_the_flat_tools_prefix() {
    let error = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [{
            "type": "mcp",
            "server_label": "alpha",
            "server_url": "https://mcp.example.test/mcp",
            "defer_loading": "no"
        }]
    })))
    .expect_err("非布尔的 defer_loading");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "tools[0].defer_loading");
}

#[test]
fn unknown_official_fields_are_preserved_not_rejected() {
    let tools = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [{
            "type": "mcp",
            "server_label": "deepwiki",
            "server_url": "https://mcp.example.test/mcp",
            "server_description": "wiki",
            "allowed_tools": ["read"],
            "require_approval": "always"
        }]
    })))
    .expect("tools");
    assert_eq!(tools[0].extra["server_description"], json!("wiki"));
    assert_eq!(tools[0].require_approval, Some(json!("always")));
}

#[test]
fn official_events_envelope_maps_to_one_user_turn() {
    let submission = resolve_submission(
        event_body(official_envelope(json!([
            { "type": "input_text", "text": "hello" },
            { "type": "input_text", "text": "world" }
        ]))),
        &HeaderMap::new(),
    )
    .expect("official envelope");

    assert_eq!(submission.kind, InputKind::User);
    assert_eq!(submission.mode, InputMode::Turn);
    assert_eq!(submission.text.as_deref(), Some("hello\nworld"));
    assert!(submission.attachments.is_empty());
    assert!(submission.plugin_selections.is_empty());
    assert!(submission.original_draft.is_none());
    let generated = uuid::Uuid::parse_str(&submission.input_id).expect("generated UUID");
    assert_eq!(
        generated.get_version_num(),
        7,
        "the no-key carve-out generates a UUIDv7"
    );
}

#[test]
fn official_events_envelope_reuses_the_idempotency_key() {
    let input_id = "0192F0C5-0000-7000-8000-0000000000C1";
    let submission = resolve_submission(
        event_body(official_envelope(json!([
            { "type": "input_text", "text": "via header" }
        ]))),
        &idempotency_headers(input_id),
    )
    .expect("official envelope with key");

    assert_eq!(submission.input_id, input_id);
    assert_eq!(submission.text.as_deref(), Some("via header"));
}

#[test]
fn official_events_envelope_derives_a_stable_id_for_an_opaque_key() {
    let headers = idempotency_headers("submit-hello");
    let envelope = official_envelope(json!([{ "type": "input_text", "text": "hello" }]));
    let first = resolve_submission(event_body(envelope.clone()), &headers).unwrap();
    let retry = resolve_submission(event_body(envelope), &headers).unwrap();
    assert_eq!(first.input_id, "4f126633-b225-54ae-83d3-25fcc0285b6e");
    assert_eq!(retry.input_id, first.input_id);
}

/// [回归测试] 兼容非 UUID header 后，原生 `inputId` 仍须通过原有 UUID 校验。
#[test]
fn official_events_accept_an_opaque_header_but_native_input_id_rejects_it() {
    let key = "not-a-uuid";
    let headers = idempotency_headers(key);
    let official = official_envelope(json!([{ "type": "input_text", "text": "hello" }]));
    let input = resolve_submission(event_body(official), &headers).expect("opaque header");
    assert_eq!(
        uuid::Uuid::parse_str(&input.input_id)
            .unwrap()
            .get_version_num(),
        5
    );
    assert_eq!(input.text.as_deref(), Some("hello"));

    let native = event_body(json!({"inputId": key, "text": "hello"}));
    let error = resolve_submission(native, &headers).expect_err("non-UUID body inputId");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(error.message(), "inputId must be a UUID");
}

#[test]
fn native_input_id_must_be_a_uuid_and_match_the_resolved_header_id() {
    let headers = idempotency_headers("submit-hello");
    let with_header_only =
        resolve_submission(event_body(json!({"text":"hello"})), &headers).unwrap();
    let id = &with_header_only.input_id;
    let body = event_body(json!({"inputId": id, "text":"hello"}));
    assert_eq!(
        resolve_submission(body, &headers).unwrap(),
        with_header_only
    );
    for (body_id, expected) in [
        (
            "0192f0c5-0000-7000-8000-0000000000c1",
            "inputId and Idempotency-Key disagree",
        ),
        ("submit-hello", "inputId must be a UUID"),
    ] {
        let error = resolve_submission(
            event_body(json!({"inputId":body_id,"text":"hello"})),
            &headers,
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BadRequest);
        assert_eq!(error.message(), expected);
        assert!(error.details().is_null());
    }
}

#[test]
fn empty_and_non_ascii_idempotency_headers_keep_the_existing_boundary() {
    let body = || event_body(json!({"text":"hello"}));
    let missing = resolve_submission(body(), &idempotency_headers("")).unwrap_err();
    assert!(missing.message().contains("inputId is required"));
    let mut headers = HeaderMap::new();
    headers.insert(
        "idempotency-key",
        HeaderValue::from_bytes(&[0xc3, 0xa9]).unwrap(),
    );
    let error = resolve_submission(body(), &headers).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::BadRequest);
    assert_eq!(error.message(), "Idempotency-Key must be ASCII");
}

#[test]
fn native_event_body_without_input_id_still_requires_one() {
    let error = resolve_submission(event_body(json!({ "text": "hello" })), &HeaderMap::new())
        .expect_err("native path must not generate inputId");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert!(error.message().contains("inputId is required"), "{error:?}");
}

#[test]
fn official_events_envelope_accepts_only_one_event() {
    let message_event = json!({
        "type": "agent.session.input.message",
        "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "a" }] }]
    });

    let error = resolve_submission(
        event_body(json!({ "events": [message_event.clone(), message_event] })),
        &HeaderMap::new(),
    )
    .expect_err("multiple events");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events");
    assert!(error.message().contains("only one event"), "{error:?}");

    let error = resolve_submission(event_body(json!({ "events": [] })), &HeaderMap::new())
        .expect_err("empty events");
    assert_eq!(field(&error), "events");
}

#[test]
fn official_events_envelope_accepts_only_one_user_message() {
    let error = resolve_submission(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.message",
                "input": [
                    { "role": "user", "content": [{ "type": "input_text", "text": "a" }] },
                    { "role": "user", "content": [{ "type": "input_text", "text": "b" }] }
                ]
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("multiple messages");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].input");

    let error = resolve_submission(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.message",
                "input": []
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("empty messages");
    assert_eq!(field(&error), "events[0].input");
}

#[test]
fn official_events_envelope_rejects_image_content_at_its_index() {
    let error = resolve_submission(
        event_body(official_envelope(json!([
            { "type": "input_text", "text": "before" },
            { "type": "input_image", "image_url": "https://example.invalid/x.png" }
        ]))),
        &HeaderMap::new(),
    )
    .expect_err("input_image is unsupported");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].input[0].content[1]");
    assert!(error.message().contains("input_text"), "{error:?}");
}

#[test]
fn official_events_envelope_rejects_unknown_event_types_by_name() {
    for kind in [
        "agent.session.input.tool_result",
        "agent.session.input.computer_use_approval_request_result",
        "mcp_approval_request_result",
        "agent.session.input.unknown",
    ] {
        let error = resolve_submission(
            event_body(json!({ "events": [{ "type": kind }] })),
            &HeaderMap::new(),
        )
        .expect_err("unsupported event type");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{kind}");
        assert_eq!(field(&error), "events[0].type", "{kind}");
        assert!(error.message().contains("agent.session.input.message"));
    }
}

#[test]
fn official_cancel_resolves_to_control_without_a_user_input() {
    for (key, resolved) in [
        (None, None),
        (
            Some("0192f0c5-0000-7000-8000-0000000000c1"),
            Some("0192f0c5-0000-7000-8000-0000000000c1"),
        ),
        (
            Some("submit-hello"),
            Some("4f126633-b225-54ae-83d3-25fcc0285b6e"),
        ),
    ] {
        let headers = key.map(idempotency_headers).unwrap_or_default();
        let event = resolve_event(
            event_body(json!({"events": [{"type":"agent.session.input.cancel"}]})),
            &headers,
        )
        .expect("cancel");
        let super::SubmitEvent::Input(input) = event else {
            panic!("expected control input")
        };
        assert_eq!(input.kind, InputKind::Control);
        assert_eq!(input.mode, InputMode::Turn);
        assert_eq!(input.text.as_deref(), Some("cancel"));
        assert!(
            input.attachments.is_empty()
                && input.plugin_selections.is_empty()
                && input.original_draft.is_none()
        );
        if let Some(expected) = resolved {
            assert_eq!(input.input_id, expected);
        } else {
            assert_eq!(
                uuid::Uuid::parse_str(&input.input_id)
                    .unwrap()
                    .get_version_num(),
                7
            );
        }
    }
}

#[test]
fn official_cancel_rejects_input_fields_mixed_shapes_and_batches() {
    let cancel = "agent.session.input.cancel";
    for (body, expected) in [
        (
            json!({"events": [{"type": cancel, "input": []}]}),
            "events[0].input",
        ),
        (
            json!({"events": [{"type": cancel, "input": null}]}),
            "events[0].input",
        ),
        (
            json!({"events": [{"type": cancel, "reason": "stop"}]}),
            "events[0].reason",
        ),
        (
            json!({"events": [{"type": cancel}, {"type":"agent.session.input.message"}]}),
            "events",
        ),
        (
            json!({"events": [{"type": cancel}], "kind":"control"}),
            "kind",
        ),
    ] {
        let error =
            resolve_event(event_body(body), &HeaderMap::new()).expect_err("malformed cancel");
        assert_eq!(error.kind(), ErrorKind::BadRequest);
        assert_eq!(error.code(), ErrorCode::InvalidInput);
        assert_eq!(field(&error), expected);
    }
}

#[test]
fn official_events_envelope_rejects_unknown_event_fields() {
    let error = resolve_submission(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.message",
                "input": [],
                "unexpected": true
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("unsupported event field");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].unexpected");
}

#[test]
fn official_events_envelope_cannot_be_mixed_with_native_fields() {
    let envelope = official_envelope(json!([{ "type": "input_text", "text": "hello" }]));
    for (native, expected) in [
        (
            json!({ "inputId": uuid::Uuid::now_v7().to_string() }),
            "inputId",
        ),
        (json!({ "kind": "control" }), "kind"),
        (json!({ "mode": "steer" }), "mode"),
        (json!({ "text": "native" }), "text"),
        (json!({ "attachments": [] }), "attachments"),
        (json!({ "pluginSelections": [] }), "pluginSelections"),
        (json!({ "originalDraft": "draft" }), "originalDraft"),
    ] {
        let mut mixed = envelope.clone();
        let object = mixed.as_object_mut().expect("object");
        for (key, value) in native.as_object().expect("native fields") {
            object.insert(key.clone(), value.clone());
        }
        let error = resolve_submission(event_body(mixed), &HeaderMap::new())
            .expect_err("mixed envelope and native fields");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{expected}");
        assert_eq!(field(&error), expected);
    }
}

#[test]
fn official_events_envelope_keeps_the_existing_empty_input_check() {
    let error = resolve_submission(
        event_body(official_envelope(
            json!([{ "type": "input_text", "text": "   " }]),
        )),
        &HeaderMap::new(),
    )
    .expect_err("blank text");

    assert_eq!(error.code(), ErrorCode::EmptyInput);
}

#[test]
fn an_approval_result_event_resolves_to_a_decision() {
    let event = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_0192f0c5-0000-7000-8000-000000000001",
                "response": { "type": "mcp_tool_call", "decision": "approve" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect("approval event");
    let super::SubmitEvent::Approval(answer) = event else {
        panic!("expected an approval answer");
    };
    assert_eq!(
        answer.request_id,
        "appr_0192f0c5-0000-7000-8000-000000000001"
    );
    assert_eq!(answer.decision, crate::domain::ApprovalDecision::Approve);
    assert!(answer.input_id.is_none());
}

#[test]
fn the_native_top_level_decision_alias_still_resolves() {
    let event = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "requestId": "appr_alias",
                "decision": "deny",
            }]
        })),
        &HeaderMap::new(),
    )
    .expect("native extension");
    let super::SubmitEvent::Approval(answer) = event else {
        panic!("expected an approval answer");
    };
    assert_eq!(answer.request_id, "appr_alias");
    assert_eq!(answer.decision, crate::domain::ApprovalDecision::Deny);
}

#[test]
fn an_approval_result_uses_the_same_derived_id_for_an_opaque_key() {
    let event = resolve_event(
        event_body(json!({"events": [{
            "type":"agent.session.input.mcp_approval_request_result",
            "request_id":"appr_1",
            "response":{"type":"mcp_tool_call", "decision":"approve"},
        }]})),
        &idempotency_headers("submit-hello"),
    )
    .unwrap();
    let super::SubmitEvent::Approval(answer) = event else {
        panic!("expected an approval answer");
    };
    assert_eq!(
        answer.input_id.as_deref(),
        Some("4f126633-b225-54ae-83d3-25fcc0285b6e")
    );
}

#[test]
fn an_approval_response_type_must_be_mcp_tool_call() {
    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
                "response": { "type": "computer_use", "decision": "approve" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("wrong response type");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].response.type");
    assert!(error.message().contains("mcp_tool_call"));
}

#[test]
fn an_approval_result_carries_the_idempotency_key_and_rejects_unknown_decisions() {
    let key = "0192f0c5-0000-7000-8000-0000000000bb";
    let event = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
                "response": { "type": "mcp_tool_call", "decision": "cancel" },
            }]
        })),
        &idempotency_headers(key),
    )
    .expect("approval event");
    let super::SubmitEvent::Approval(answer) = event else {
        panic!("expected an approval answer");
    };
    assert_eq!(answer.input_id.as_deref(), Some(key));
    assert_eq!(answer.decision, crate::domain::ApprovalDecision::Cancel);

    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
                "response": { "type": "mcp_tool_call", "decision": "maybe" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("unknown decision");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].response.decision");
    assert!(error.message().contains("approve"));
}

#[test]
fn an_approval_result_requires_the_pending_id() {
    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "response": { "type": "mcp_tool_call", "decision": "approve" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("missing id");
    assert_eq!(field(&error), "events[0].request_id");
}

#[test]
fn an_approval_result_requires_the_official_response_object() {
    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("missing response");
    assert_eq!(field(&error), "events[0].response");

    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
                "response": { "type": "mcp_tool_call" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("missing decision");
    assert_eq!(field(&error), "events[0].response.decision");
}

fn metrics_query(value: serde_json::Value) -> super::MetricsQuery {
    serde_json::from_value(value).expect("metrics query")
}

#[test]
fn the_metrics_window_defaults_to_one_day_and_is_bounded() {
    const DAY_US: i64 = 24 * 60 * 60 * 1_000_000;
    let now = 1_700_000_000_000_000;
    let window = super::resolve_metrics_window(&metrics_query(json!({})), now).expect("default");
    assert_eq!(window.end_time, now);
    assert_eq!(window.start_time, now - DAY_US);
    assert_eq!(window.limit, super::MetricsWindow::DEFAULT_LIMIT);

    let explicit = super::resolve_metrics_window(
        &metrics_query(json!({ "start_time": 10, "end_time": 20, "limit": 3 })),
        now,
    )
    .expect("explicit");
    assert_eq!((explicit.start_time, explicit.end_time), (10, 20));
    assert_eq!(explicit.limit, 3);

    let inverted = super::resolve_metrics_window(
        &metrics_query(json!({ "start_time": 21, "end_time": 20 })),
        now,
    )
    .expect_err("start after end");
    assert_eq!(field(&inverted), "start_time");

    let too_wide = super::resolve_metrics_window(
        &metrics_query(json!({
            "start_time": 0,
            "end_time": super::MetricsWindow::MAX_WINDOW_US + 1,
        })),
        now,
    )
    .expect_err("window above the cap");
    assert_eq!(field(&too_wide), "start_time");

    for limit in [0, super::MetricsWindow::MAX_LIMIT + 1] {
        let error = super::resolve_metrics_window(&metrics_query(json!({ "limit": limit })), now)
            .expect_err("limit outside the bound");
        assert_eq!(field(&error), "limit", "{limit}");
    }
}

#[test]
fn the_metrics_window_accepts_the_exact_cap() {
    let window = super::resolve_metrics_window(
        &metrics_query(json!({
            "start_time": 0,
            "end_time": super::MetricsWindow::MAX_WINDOW_US,
            "limit": super::MetricsWindow::MAX_LIMIT,
        })),
        1_700_000_000_000_000,
    )
    .expect("the documented maximum is accepted");
    assert_eq!(window.limit, super::MetricsWindow::MAX_LIMIT);
}

// ── environments.files ──────────────────────────────────────────────────────

fn file_body(value: serde_json::Value) -> super::EnvironmentFileCreateBody {
    serde_json::from_value(value).expect("environment file body")
}

fn files_query(value: serde_json::Value) -> super::EnvironmentFilesQuery {
    serde_json::from_value(value).expect("environment files query")
}

fn update_body(value: serde_json::Value) -> super::UpdateSessionBody {
    serde_json::from_value(value).expect("update body")
}

#[test]
fn an_inline_file_is_accepted_and_keeps_the_caller_path_and_data() {
    let request = super::resolve_environment_file_create(file_body(json!({
        "type": "inline",
        "path": "/workspace/notes/a.txt",
        "data": "aGVsbG8=",
    })))
    .expect("inline file");
    assert_eq!(request.path, "/workspace/notes/a.txt");
    assert_eq!(request.data, "aGVsbG8=", "桥的线协议要 base64 原文");
}

#[test]
fn a_file_id_variant_is_a_422_that_names_the_type_field() {
    let error = super::resolve_environment_file_create(file_body(json!({
        "type": "file_id",
        "file_id": "file_1",
        "path": "/workspace/notes/a.txt",
    })))
    .expect_err("file_id is a stated contract gap");
    assert_eq!(error.kind(), ErrorKind::Unprocessable);
    assert_eq!(error.code(), ErrorCode::UnsupportedContract);
    assert_eq!(field(&error), "type");
    assert_eq!(error.details()["resource"], json!("environments.files"));
    assert_eq!(error.details()["reason"], json!("files_api_unavailable"));
    assert_eq!(error.details()["supported"], json!(["inline"]));
}

#[test]
fn the_official_workspace_path_matrix_is_rejected_on_create() {
    for path in [
        "/workspace",
        "/workspace/../etc/passwd",
        "/workspace/a//b",
        "/workspace/a/./b",
        "/workspace/a\\b",
        "/workspace/a\0b",
        "/etc/passwd",
        "workspace/a",
        "/workspace/.codex/x",
        "/workspace/.managed-agents/x",
        "/workspace/.managed-agents-1/x",
        "/workspace/outputs",
        // 保留目录按 ASCII 大小写不敏感比较：大小写不敏感的 APFS 上
        // `.Codex` 与 `.codex` 是同一物理目录。
        "/workspace/.Codex/x",
        "/workspace/.MANAGED-AGENTS/x",
        "/workspace/.Managed-Agents-1/x",
        "/workspace/Outputs",
        "/workspace/",
    ] {
        let error = super::resolve_environment_file_create(file_body(json!({
            "type": "inline",
            "path": path,
            "data": "",
        })))
        .expect_err(path);
        assert_eq!(error.code(), ErrorCode::InvalidRequest, "{path}");
        assert_eq!(field(&error), "path", "{path}");
    }

    // 合法边界：`/workspace/outputs` 只有整串被保留，子路径可写；大小写变体
    // 只在保留目录的折叠比较下命中，普通目录不受影响。
    for path in [
        "/workspace/a",
        "/workspace/a/b.txt",
        "/workspace/outputs/x",
        "/workspace/Codex/x",
        "/workspace/Outputs/x",
        "/workspace/a/CODEX",
    ] {
        super::resolve_environment_file_create(file_body(json!({
            "type": "inline",
            "path": path,
            "data": "",
        })))
        .unwrap_or_else(|error| panic!("{path}: {error:?}"));
    }
}

#[test]
fn over_long_or_over_deep_paths_are_rejected() {
    let long_component = format!("/workspace/{}", "a".repeat(4090));
    let deep = format!("/workspace/{}", vec!["a"; 129].join("/"));
    for path in [long_component, deep] {
        let error = super::resolve_environment_file_create(file_body(json!({
            "type": "inline",
            "path": path,
            "data": "",
        })))
        .expect_err("bounded path");
        assert_eq!(field(&error), "path");
    }
}

#[test]
fn inline_data_must_be_canonical_standard_base64() {
    for data in ["!!!!", "aGVsbG8", "aGVs bG8=", "aGVsbG8\u{000b}"] {
        let error = super::resolve_environment_file_create(file_body(json!({
            "type": "inline",
            "path": "/workspace/a.txt",
            "data": data,
        })))
        .expect_err(data);
        assert_eq!(error.kind(), ErrorKind::BadRequest, "{data}");
        assert_eq!(field(&error), "data", "{data}");
        assert_eq!(error.details()["reason"], json!("invalid_base64"), "{data}");
    }
}

#[test]
fn inline_data_above_four_mebibytes_is_a_413() {
    use base64::Engine as _;
    let oversized = base64::engine::general_purpose::STANDARD.encode(vec![
        0u8;
        crate::domain::MAX_ENVIRONMENT_FILE_BYTES
            + 1
    ]);
    let error = super::resolve_environment_file_create(file_body(json!({
        "type": "inline",
        "path": "/workspace/big.bin",
        "data": oversized,
    })))
    .expect_err("decoded size above the gateway limit");
    assert_eq!(error.kind(), ErrorKind::PayloadTooLarge);
    assert_eq!(error.code(), ErrorCode::RequestTooLarge);
    assert_eq!(field(&error), "data");
}

#[test]
fn the_files_window_defaults_to_desc_twenty_and_passes_the_cursor_through() {
    let default =
        super::resolve_environment_files_window(&files_query(json!({}))).expect("default window");
    assert_eq!(default.order, ItemOrder::Desc);
    assert_eq!(default.limit, super::EnvironmentFilesWindow::DEFAULT_LIMIT);
    assert_eq!(default.path, None);
    assert_eq!(default.page, None);

    let explicit = super::resolve_environment_files_window(&files_query(json!({
        "limit": "5",
        "order": "asc",
        "path": "/workspace/notes",
        "page": "cGFnZS0y",
    })))
    .expect("explicit window");
    assert_eq!(explicit.order, ItemOrder::Asc);
    assert_eq!(explicit.limit, 5);
    assert_eq!(explicit.path.as_deref(), Some("/workspace/notes"));
    assert_eq!(
        explicit.page.as_deref(),
        Some("cGFnZS0y"),
        "page 是不透明游标，网关不解析"
    );

    let root = super::resolve_environment_files_window(&files_query(json!({
        "path": "/workspace",
    })))
    .expect("the workspace root is a valid list filter");
    assert_eq!(root.path.as_deref(), Some("/workspace"));
}

#[test]
fn the_files_window_rejects_out_of_range_and_unknown_values() {
    for limit in ["0", "101", "many"] {
        let error = super::resolve_environment_files_window(&files_query(json!({
            "limit": limit,
        })))
        .expect_err(limit);
        assert_eq!(error.code(), ErrorCode::InvalidQuery, "{limit}");
        assert_eq!(field(&error), "limit", "{limit}");
    }
    for (query, expected) in [
        (json!({ "order": "sideways" }), "order"),
        (json!({ "path": "/etc" }), "path"),
        (json!({ "path": "/workspace/a/../b" }), "path"),
        (json!({ "after": "x" }), "after"),
    ] {
        let error = super::resolve_environment_files_window(&files_query(query.clone()))
            .expect_err("invalid query");
        if expected == "path" {
            // 路径不是查询语法错误，而是请求值不合法：`400 invalid_request`，
            // `details.field` 指向路径本身（与桥的 `invalid_file_path` 一致）。
            assert_eq!(error.code(), ErrorCode::InvalidRequest, "{query}");
            assert_eq!(field(&error), expected, "{query}");
        } else {
            assert_eq!(error.code(), ErrorCode::InvalidQuery, "{query}");
            let details = error.details();
            assert!(
                details["field"] == json!(expected) || details["received"] == json!("sideways"),
                "{query}: {details}"
            );
        }
    }
}

#[test]
fn an_unknown_file_create_field_is_still_an_unknown_field() {
    let error = serde_json::from_value::<super::EnvironmentFileCreateBody>(json!({
        "type": "inline",
        "path": "/workspace/a",
        "data": "",
        "extra": true,
    }))
    .expect_err("deny_unknown_fields");
    assert!(error.to_string().contains("unknown field"), "{error}");
}

// ── agent.instructions is frozen at create ──────────────────────────────────

#[test]
fn instructions_updates_are_a_422_for_every_shape() {
    for value in [json!("be terse"), Value::Null, json!({"text": "x"})] {
        let error = super::resolve_update(update_body(json!({
            "agent": { "instructions": value },
        })))
        .expect_err("instructions are frozen at session create");
        assert_eq!(error.kind(), ErrorKind::Unprocessable, "{value}");
        assert_eq!(error.code(), ErrorCode::UnsupportedContract, "{value}");
        assert_eq!(field(&error), "agent.instructions", "{value}");
        assert_eq!(
            error.details()["reason"],
            json!("frozen_at_session_create"),
            "{value}"
        );
    }
}

#[test]
fn a_model_update_is_not_collateral_to_the_instructions_rule() {
    let command = super::resolve_update(update_body(json!({
        "agent": { "model": "model-b" },
    })))
    .expect("model update");
    assert_eq!(command.model.as_deref(), Some("model-b"));
}

#[test]
fn unknown_agent_fields_still_fail_serde_with_unknown_field() {
    let error = serde_json::from_value::<super::UpdateSessionBody>(json!({
        "agent": { "model": "model-b", "extra": true },
    }))
    .expect_err("deny_unknown_fields");
    assert!(error.to_string().contains("unknown field"), "{error}");
}

// ── `allowed_tools`：受支持形状准入，非法形状显式拒绝 ─────────────────────────

#[test]
fn supported_allowed_tools_shapes_are_accepted_verbatim() {
    for declared in [
        json!([]),
        json!(["lookup"]),
        json!({"tool_names": ["lookup", "search"]}),
        json!({}),
        json!({"read_only": false}),
        json!({"tool_names": null}),
    ] {
        let tools = resolve_tools(&body(json!({
            "logicalId": "agent-01",
            "agent": {"tools": [{
                "type": "mcp",
                "server_label": "alpha",
                "server_url": "https://mcp.test/mcp",
                "allowed_tools": declared,
            }]}
        })))
        .unwrap_or_else(|error| panic!("{declared} must be accepted: {error:?}"));
        assert_eq!(
            tools[0].allowed_tools,
            Some(declared.clone()),
            "the accepted declaration is stored verbatim"
        );
    }
}

#[test]
fn read_only_true_is_rejected_as_an_unsupported_contract() {
    let error = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "agent": {"tools": [{
            "type": "mcp",
            "server_label": "alpha",
            "server_url": "https://mcp.test/mcp",
            "allowed_tools": {"read_only": true, "tool_names": ["lookup"]},
        }]}
    })))
    .expect_err("read_only: true cannot authorize");

    assert_eq!(error.kind(), ErrorKind::Unprocessable);
    assert_eq!(error.code(), ErrorCode::UnsupportedContract);
    assert_eq!(
        error.details()["param"],
        json!("agent.tools[0].allowed_tools.read_only")
    );
    assert_eq!(error.details()["reason"], json!("read_only_unavailable"));
    assert_eq!(error.details()["supported"], json!(false));
}

#[test]
fn malformed_allowed_tools_report_their_nested_field_path() {
    for (declared, expected) in [
        (json!(["lookup", 1]), "agent.tools[0].allowed_tools[1]"),
        (json!([""]), "agent.tools[0].allowed_tools[0]"),
        (
            json!({"tool_names": ["lookup", 2]}),
            "agent.tools[0].allowed_tools.tool_names[1]",
        ),
        (
            json!({"tool_names": "lookup"}),
            "agent.tools[0].allowed_tools.tool_names",
        ),
        (
            json!({"read_only": "yes"}),
            "agent.tools[0].allowed_tools.read_only",
        ),
        (
            json!({"mode": "filter"}),
            "agent.tools[0].allowed_tools.mode",
        ),
        (json!("lookup"), "agent.tools[0].allowed_tools"),
    ] {
        let error = resolve_tools(&body(json!({
            "logicalId": "agent-01",
            "agent": {"tools": [{
                "type": "mcp",
                "server_label": "alpha",
                "server_url": "https://mcp.test/mcp",
                "allowed_tools": declared,
            }]}
        })))
        .expect_err("malformed allowed_tools must be rejected");
        assert_eq!(error.kind(), ErrorKind::BadRequest, "{declared}");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{declared}");
        assert_eq!(field(&error), expected, "{declared}");
    }
}

#[test]
fn duplicate_server_labels_are_rejected_with_their_index() {
    let duplicate = json!({
        "logicalId": "agent-01",
        "tools": [
            {"type": "mcp", "server_label": "alpha", "server_url": "https://a.test/mcp"},
            {"type": "mcp", "server_label": "beta", "server_url": "https://b.test/mcp"},
            {"type": "mcp", "server_label": "alpha", "server_url": "https://a.test/mcp"},
        ],
    });
    let error = resolve_tools(&body(duplicate)).expect_err("duplicate label");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "tools[2].server_label");

    // The session-update entry point applies the same identity rule.
    let error = resolve_tools_value(
        &json!([
            {"type": "mcp", "server_label": "alpha", "server_url": "https://a.test/mcp"},
            {"type": "mcp", "server_label": "alpha", "server_url": "https://a.test/mcp"},
        ]),
        "agent.tools",
    )
    .expect_err("duplicate label");
    assert_eq!(field(&error), "agent.tools[1].server_label");
}

#[test]
fn allowed_tools_validation_applies_to_the_session_update_entry_point() {
    let error = resolve_tools_value(
        &json!([{
            "type": "mcp",
            "server_label": "alpha",
            "server_url": "https://a.test/mcp",
            "allowed_tools": {"read_only": true},
        }]),
        "agent.tools",
    )
    .expect_err("read_only: true cannot authorize");
    assert_eq!(error.code(), ErrorCode::UnsupportedContract);
    assert_eq!(
        error.details()["param"],
        json!("agent.tools[0].allowed_tools.read_only")
    );
}
