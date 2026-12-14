use super::*;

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
