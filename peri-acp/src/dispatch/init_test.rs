use super::*;

fn initialize_with_meta(meta: Value) -> Value {
    json!({"protocolVersion":2,"info":{"name":"peer","version":"1"},"capabilities":{"_meta":meta}})
}

fn assert_unsupported_event_schema(meta: Value) {
    let error = validate_initialize(&initialize_with_meta(meta)).unwrap_err();
    assert_eq!(error.code, -32602);
    assert_eq!(
        error.data,
        Some(json!({"reason":"unsupported_peri_event_schema","supported":[2]}))
    );
}

#[test]
fn initialize_rejects_event_capability_without_schema_two() {
    for cap in [
        "peri.agentEvent",
        "peri.agentActivity",
        "peri.userInputQueue",
    ] {
        assert_unsupported_event_schema(json!({(cap):true}));
    }
}

#[test]
fn initialize_rejects_invalid_event_schema_values() {
    for value in [json!(1), json!("2"), Value::Null, json!(2.5), json!(2.0)] {
        assert_unsupported_event_schema(json!({"peri.eventSchema":value}));
    }
}

#[test]
fn initialize_echoes_event_schema_two_only_when_event_cap_declared() {
    for (meta, echoed) in [
        (json!({}), None),
        (json!({"peri.historyWindowV1":true}), None),
        (json!({"peri.eventSchema":2}), None),
        (
            json!({"peri.agentEvent":true,"peri.eventSchema":2}),
            Some(2),
        ),
    ] {
        let params = initialize_with_meta(meta.clone());
        validate_initialize(&params).unwrap();
        let response =
            build_initialize_response(&PeriCaps::from_client_meta(meta.as_object().unwrap()), None);
        assert_eq!(
            response["capabilities"]["_meta"]["peri.eventSchema"].as_u64(),
            echoed
        );
    }
}

#[test]
fn only_v2_is_negotiable() {
    let mut params = json!({"info":{"name":"peer","version":"1"}});
    assert_eq!(validate_initialize(&params).unwrap_err().code, -32602);
    for version in [json!("2"), json!(2.5), json!(-1), json!(65536)] {
        params["protocolVersion"] = version;
        assert_eq!(validate_initialize(&params).unwrap_err().code, -32602);
    }
    for version in [0, 1] {
        params["protocolVersion"] = json!(version);
        let error = validate_initialize(&params).unwrap_err();
        assert_eq!(error.code, -32022);
        assert_eq!(
            error.data,
            Some(json!({"requested":version,"supported":[2]}))
        );
    }
    for version in [2, 3, 65535] {
        params["protocolVersion"] = json!(version);
        validate_initialize(&params).unwrap();
    }
    params["capabilities"] = json!({"_meta":null});
    validate_initialize(&params).unwrap();
    params["capabilities"] = json!({"_meta":[]});
    assert_eq!(validate_initialize(&params).unwrap_err().code, -32602);
    params["capabilities"] = json!({});
    for key in ["clientCapabilities", "clientInfo"] {
        let mut mixed = params.clone();
        mixed[key] = json!({});
        assert_eq!(validate_initialize(&mixed).unwrap_err().code, -32602);
    }
    let response = build_initialize_response(&PeriCaps::default(), None);
    assert_eq!(response["protocolVersion"], 2);
    serde_json::from_value::<agent_client_protocol_schema::v2::InitializeResponse>(response)
        .unwrap();
}
