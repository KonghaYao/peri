use super::ClientCapabilities;
use serde_json::json;

#[test]
fn elicitation_modes_require_an_explicit_declaration() {
    let form = ClientCapabilities::capture(&json!({
        "capabilities": {"elicitation": {"form": {}}}
    }));
    assert!(form.elicitation_form);
    assert!(!form.elicitation_url);
    assert!(form.supports_peer("elicitation/create", &json!({"mode":"form"})));
    assert!(!form.supports_peer("elicitation/create", &json!({})));

    let url = ClientCapabilities::capture(&json!({
        "capabilities": {"elicitation": {"url": {}}}
    }));
    assert!(!url.elicitation_form);
    assert!(url.elicitation_url);
    assert!(url.supports_peer("elicitation/create", &json!({"mode":"url"})));
    assert!(
        !url.supports_peer("elicitation/create", &json!({"mode":"form"})),
        "url-only clients cannot answer form elicitations"
    );

    // Absent, null and malformed declarations all mean "not advertised": a
    // malformed value must not unlock a request the client cannot answer.
    for absent in [
        json!({}),
        json!({"capabilities": {}}),
        json!({"capabilities": {"elicitation": null}}),
        json!({"capabilities": {"elicitation": {"form": null}}}),
        json!({"capabilities": {"elicitation": {"form": true}}}),
        // The v1 field name is not a v2 declaration.
        json!({"clientCapabilities": {"elicitation": {"form": {}}}}),
    ] {
        let caps = ClientCapabilities::capture(&absent);
        assert!(!caps.elicitation_form, "{absent}");
        assert!(!caps.elicitation_url, "{absent}");
    }
}

#[test]
fn stdio_advertises_the_intersection_of_declared_and_supported_methods() {
    for requested in [false, true] {
        for echoed in [false, true] {
            let mut client = ClientCapabilities::capture(&json!({
                "capabilities":{"_meta":{"peri.extensions":requested}}
            }));
            let mut response =
                crate::dispatch::build_initialize_response(&Default::default(), None);
            response["capabilities"]["_meta"]["peri.extensions"] = json!(echoed);
            client.negotiate(&mut response);
            assert_eq!(client.extensions, requested && echoed);
            let session = &response["capabilities"]["session"];
            assert!(session.get("fork").is_none());
            assert_eq!(session["mcp"]["acp"].is_object(), client.extensions);
            assert!(session["mcp"]["http"].is_object());
            assert!(session["mcp"]["stdio"].is_object());
            assert!(session["prompt"]["image"].is_object());
            assert!(session["delete"].is_object());
            assert_eq!(
                response["capabilities"]["_meta"].is_object(),
                client.extensions
            );
            assert_eq!(response["protocolVersion"], 2);
            assert!(response["info"]["name"].is_string());
        }
    }
}

#[test]
fn stdio_only_echoes_subscribed_event_channels() {
    for name in [
        "peri.agentEvent",
        "peri.agentActivity",
        "peri.userInputQueue",
    ] {
        let mut client = ClientCapabilities::capture(&json!({
            "capabilities":{"_meta":{"peri.extensions":true,(name):true,"peri.eventSchema":2}}
        }));
        let mut response = json!({"capabilities":{"_meta":{
            "peri.extensions":true,"peri.agentEvent":true,"peri.agentActivity":true,
            "peri.userInputQueue":true,"peri.eventSchema":2,
        }}});
        client.negotiate(&mut response);
        assert_eq!(
            response["capabilities"]["_meta"],
            json!({
                "peri.extensions":true,(name):true,"peri.eventSchema":2
            })
        );
        assert_eq!(client.agent_event, name == "peri.agentEvent");
        assert_eq!(client.agent_activity, name == "peri.agentActivity");
        assert_eq!(client.user_input_queue, name == "peri.userInputQueue");
    }
}

#[test]
fn stdio_keeps_server_app_capabilities_and_omits_unavailable_peer_routes() {
    let mut client = ClientCapabilities::capture(&json!({
        "capabilities":{"_meta":{"peri.extensions":true}}
    }));
    let mut response = json!({"capabilities":{"_meta":{
        "peri.extensions":true, "peri.mcpApps":{"version":1}, "peri.historyWindowV1":true,
        "peri.history":{"version":2}, "peri.mcpControlV1":true, "peri.eventSchema":2,"peri.agentActivity":true,
        "peri.unstableEvent":true, "peri.historyPagination":true
    }}});
    client.negotiate(&mut response);
    assert_eq!(
        response["capabilities"]["_meta"],
        json!({
            "peri.extensions":true,"peri.mcpApps":{"version":1},
            "peri.unstableEvent":true,"peri.historyPagination":true
        })
    );
}
