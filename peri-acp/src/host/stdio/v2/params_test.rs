use super::super::harness::CWD;
use super::{initialize_params, prompt_blocks, setup_params};
use serde_json::json;

#[test]
fn initialize_keeps_v2_peer_declarations_and_adds_internal_capabilities() {
    let params = initialize_params(json!({
        "protocolVersion": 2,
        "info": {"name": "client", "version": "1"},
        "capabilities": {"elicitation": {"form": {}}, "_meta":{"peri.extensions":true}}
    }))
    .unwrap();
    assert_eq!(params["protocolVersion"], 2);
    assert_eq!(params["info"]["name"], "client");
    let capabilities = &params["capabilities"];
    assert_eq!(capabilities["elicitation"], json!({"form": {}}));
    assert_eq!(capabilities["_meta"]["peri.extensions"], true);
    assert_eq!(capabilities["_meta"]["peri.userInputQueue"], true);
    assert_eq!(capabilities["_meta"]["peri.replay"], true);
}

#[test]
fn setup_requires_an_absolute_cwd_and_refuses_unadvertised_fields() {
    assert!(setup_params(&json!({"cwd": CWD})).is_ok());
    assert_eq!(
        setup_params(&json!({})).unwrap_err().code,
        -32602,
        "cwd is required"
    );
    assert_eq!(
        setup_params(&json!({"cwd": "relative/path"}))
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        setup_params(&json!({"cwd": CWD, "additionalDirectories": ["/other"]}))
            .unwrap_err()
            .code,
        -32602,
        "additionalDirectories is not advertised"
    );
    assert!(setup_params(&json!({"cwd": CWD, "additionalDirectories": []})).is_ok());
    assert_eq!(
        setup_params(&json!({"cwd": CWD, "systemPrompt": {"text": "hi"}}))
            .unwrap_err()
            .code,
        -32602,
        "systemPrompt is not advertised"
    );
    assert!(setup_params(&json!({"cwd": CWD, "systemPrompt": null})).is_ok());
}

#[test]
fn prompt_content_accepts_text_image_and_resource_links_only() {
    let accepted = prompt_blocks(&json!({"prompt": [
        {"type": "text", "text": "hello"},
        {"type": "image", "mimeType": "image/png", "data": "AA=="},
        {"type": "resource_link", "uri": "file:///notes.md", "name": "notes.md"}
    ]}))
    .unwrap();
    assert_eq!(
        json!(accepted.content),
        json!([
            {"type":"text","text":"hello"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA=="}},
            {"type":"text","text":"notes.md: file:///notes.md"}
        ])
    );
    let blocks = accepted.echo.as_array().unwrap();
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(
        blocks[1],
        json!({"type":"image","mimeType":"image/png","data":"AA=="})
    );
    assert_eq!(blocks[2]["type"], "text");
    assert_eq!(blocks[2]["text"], "notes.md: file:///notes.md");

    for unsupported in [
        json!({"prompt": []}),
        json!({"prompt": [{"type": "audio", "mimeType": "audio/wav", "data": "AA=="}]}),
        json!({"prompt": [{"type": "resource", "resource": {"uri": "file:///a"}}]}),
        json!({"prompt": [{"type": "text"}]}),
        json!({}),
    ] {
        assert_eq!(
            prompt_blocks(&unsupported).unwrap_err().code,
            -32602,
            "{unsupported}"
        );
    }
}

#[test]
fn individual_peri_flags_do_not_negotiate_the_extension_surface() {
    let params = initialize_params(json!({
        "protocolVersion":2, "info":{"name":"client","version":"1"},
        "capabilities": {"_meta":{
            "peri.history":{"versions":[2]}, "peri.eventSchema":2,"peri.agentEvent":true,
            "peri.historyPagination":true, "other.example/cap":1
        }}
    }))
    .unwrap();
    assert_eq!(
        params["capabilities"]["_meta"],
        json!({
            "other.example/cap":1,"peri.agentEvent":true,"peri.eventSchema":2,"peri.userInputQueue":true,"peri.replay":true
        })
    );
}

#[test]
fn extensions_negotiate_only_routes_supported_over_stdio() {
    let mut params = json!({
        "protocolVersion":2,"info":{"name":"sdk","version":"1"},
        "capabilities":{"_meta":{
            "peri.extensions":true, "peri.historyWindowV1":true, "peri.historyPagination":true,
            "peri.eventSchema":2,"peri.agentActivity":true, "peri.oauth":true,"peri.mcpControlV1":true,
            "peri.rewind":true, "peri.prediction":true,"peri.agentEvent":true,
            "peri.sessionWorkspaceV1":true,"peri.tokenStats":true,"peri.planEntryActiveForm":true,
            "peri.systemReminder":true,"peri.unstableEvent":true, "other/cap":1
        }}
    });
    let forwarded = initialize_params(params.clone()).unwrap();
    assert_eq!(
        forwarded["capabilities"]["_meta"],
        json!({
            "peri.extensions":true,"peri.eventSchema":2,"peri.userInputQueue":true,"peri.replay":true,
            "peri.historyPagination":true,"peri.agentEvent":true,"peri.agentActivity":true,"peri.sessionWorkspaceV1":true,
            "peri.tokenStats":true,"peri.planEntryActiveForm":true,
            "peri.systemReminder":true,"peri.unstableEvent":true,"other/cap":1
        })
    );
    params["capabilities"]["_meta"]["peri.history"] =
        json!({"versions":[2],"requestedProfile":"windowed"});
    assert_eq!(initialize_params(params).unwrap_err().code, -32602);
}
