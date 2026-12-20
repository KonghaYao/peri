//! Session MCP declaration normalization and policy contract.
use serde_json::json;

use super::{resolve_tools, resolve_tools_value, CreateSessionBody};
use crate::domain::{ErrorCode, ErrorKind};

fn body(value: serde_json::Value) -> CreateSessionBody {
    serde_json::from_value(value).expect("create body")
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
fn reserved_server_labels_are_rejected_case_insensitively() {
    for label in [
        "workspace",
        "Workspace",
        "WORKSPACE",
        "peri",
        "Peri",
        "PERI",
        "swarm_artifacts",
        "Swarm_Artifacts",
        "SWARM_ARTIFACTS",
    ] {
        for (payload, expected_field) in [
            (
                json!({
                    "logicalId": "agent-01",
                    "tools": [{
                        "type": "mcp",
                        "server_label": label,
                        "server_url": "https://mcp.example.test/mcp"
                    }]
                }),
                "tools[0].server_label",
            ),
            (
                json!({
                    "logicalId": "agent-01",
                    "agent": {"tools": [{
                        "type": "mcp",
                        "server_label": label,
                        "server_url": "https://mcp.example.test/mcp"
                    }]}
                }),
                "agent.tools[0].server_label",
            ),
        ] {
            let error = resolve_tools(&body(payload)).expect_err("reserved server label");
            assert_eq!(error.kind(), ErrorKind::Conflict, "{label}");
            assert_eq!(error.code(), ErrorCode::IdentityConflict, "{label}");
            assert_eq!(field(&error), expected_field, "{label}");
            assert_eq!(error.details()["serverLabel"], json!(label), "{label}");
            assert_eq!(
                error.details()["reason"],
                json!("reserved_server_label"),
                "{label}"
            );
            assert!(
                !error.message().contains("workspace"),
                "error message must not leak internal binding details: {label}"
            );
        }
    }

    // The session-update entry point shares the same gate.
    let error = resolve_tools_value(
        &json!([{
            "type": "mcp",
            "server_label": "Swarm_Artifacts",
            "server_url": "https://mcp.example.test/mcp"
        }]),
        "agent.tools",
    )
    .expect_err("reserved label on update");
    assert_eq!(error.kind(), ErrorKind::Conflict);
    assert_eq!(error.code(), ErrorCode::IdentityConflict);
    assert_eq!(field(&error), "agent.tools[0].server_label");
    assert_eq!(error.details()["serverLabel"], json!("Swarm_Artifacts"));
}

#[test]
fn reserved_server_label_error_names_the_offending_index() {
    let error = resolve_tools(&body(json!({
        "logicalId": "agent-01",
        "tools": [
            {"type": "mcp", "server_label": "alpha", "server_url": "https://a.test/mcp"},
            {"type": "mcp", "server_label": "Peri", "server_url": "https://b.test/mcp"}
        ]
    })))
    .expect_err("reserved second label");
    assert_eq!(field(&error), "tools[1].server_label");
    assert_eq!(error.details()["serverLabel"], json!("Peri"));
}

#[test]
fn labels_that_only_resemble_reserved_names_remain_available() {
    for label in [
        "workspace-companion",
        "workspace_tools",
        "peri-tools",
        "periscope",
        "swarm-artifacts",
        "swarm_artifacts_backup",
        "deepwiki",
    ] {
        for payload in [
            json!({
                "logicalId": "agent-01",
                "tools": [{
                    "type": "mcp",
                    "server_label": label,
                    "server_url": "https://mcp.example.test/mcp"
                }]
            }),
            json!({
                "logicalId": "agent-01",
                "agent": {"tools": [{
                    "type": "mcp",
                    "server_label": label,
                    "server_url": "https://mcp.example.test/mcp"
                }]}
            }),
        ] {
            let tools = resolve_tools(&body(payload)).expect("legal label");
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].server_label, label);
        }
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

#[test]
fn explicit_no_tools_never_inherits_a_conflicting_alias() {
    let granted =
        json!([{"type":"mcp","server_label":"example","server_url":"https://example.test/mcp"}]);
    for empty in [json!([]), json!(null)] {
        for request in [
            json!({"tools":empty,"agent":{"tools":granted}}),
            json!({"tools":granted,"agent":{"tools":empty}}),
        ] {
            let error =
                resolve_tools(&body(request)).expect_err("a conflicting alias is ambiguous");
            assert_eq!(field(&error), "tools");
        }
    }
}
