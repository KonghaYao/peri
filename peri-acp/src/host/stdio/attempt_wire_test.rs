use super::*;

async fn mock_config(
    tmp: &tempfile::TempDir,
) -> (AcpServerConfig, mockito::ServerGuard, mockito::Mock) {
    let mut server = mockito::Server::new_async().await;
    let mock = server.mock("POST", mockito::Matcher::Any)
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body("data: {\"id\":\"mock-attempt\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
        .create_async().await;
    let mut provider = make_provider_config("local", "openai", "test", "test-model");
    provider.base_url = server.url();
    let config = make_peri_config_with_provider(provider);
    let provider = LlmProvider::from_config(&config).unwrap();
    (
        make_server_config(config, provider, tmp).await,
        server,
        mock,
    )
}

#[tokio::test]
async fn attempt_rpc_available_and_removed_method_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, _server, _mock) = mock_config(&tmp).await;
    let mut events = cfg.controller.subscribe();
    let (transport, mut input, mut output) = duplex_transport();
    let task = tokio::spawn(host::run_acp_server(Arc::new(transport), cfg));
    send_initialize(&mut input, &mut output).await;
    let session = send_request_and_read_result(
        &mut input,
        &mut output,
        2,
        "session/new",
        json!({"cwd":tmp.path()}),
    )
    .await;
    let params = json!({"sessionId":session["sessionId"],"requestId":"wire-request","message":{"role":"user","content":"check execution"}});
    let removed = ["_peri", "turn"].join("/");
    write_line(
        &mut input,
        &json!({"jsonrpc":"2.0","id":3,"method":removed,"params":params}).to_string(),
    )
    .await;
    loop {
        let response: Value = serde_json::from_str(&read_line(&mut output).await).unwrap();
        if response["id"] == 3 {
            assert_eq!(response["error"]["code"], -32601);
            break;
        }
    }
    let response =
        send_request_and_read_result(&mut input, &mut output, 4, "_peri/attempt", params).await;
    assert_eq!(response["stopReason"], "end_turn");
    use peri_acp_types::event::{AttemptStatus, ExecutorEvent};
    let mut started = None;
    let mut ended = None;
    while let Ok(Some(message)) = events.try_recv() {
        if Some(message.envelope.session_id.as_str()) != session["sessionId"].as_str() {
            continue;
        }
        match message.event {
            Some(ExecutorEvent::AttemptStarted { attempt_id, .. }) => {
                assert_eq!(message.envelope.attempt_id, attempt_id);
                started = Some(attempt_id);
            }
            Some(ExecutorEvent::AttemptEnded {
                attempt_id,
                status,
                error_kind,
                ..
            }) => {
                assert_eq!(status, AttemptStatus::Done);
                assert!(error_kind.is_none());
                assert_eq!(message.envelope.attempt_id, attempt_id);
                ended = Some(attempt_id);
            }
            _ => {}
        }
    }
    let started = started.expect("同一次宿主执行必须发布 AttemptStarted");
    assert_eq!(ended.as_deref(), Some(started.as_str()));
    assert_ne!(started, "wire-request");
    assert!(uuid::Uuid::parse_str(&started).is_ok());
    await_server_exit(task, input).await;
}

#[tokio::test]
async fn stdio_rejects_wrong_event_schema_before_internal_queue_enablement() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, _server, _mock) = mock_config(&tmp).await;
    let (transport, mut input, mut output) = duplex_transport();
    let wire =
        super::super::v2::V2Stdio::new(Arc::new(transport), Arc::clone(&cfg.permission_mode));
    let task = tokio::spawn(host::run_acp_server(Arc::new(wire), cfg));
    for (id, meta) in [
        json!({"peri.agentEvent":true}),
        json!({"peri.agentActivity":true}),
        json!({"peri.userInputQueue":true}),
        json!({"peri.extensions":true,"peri.eventSchema":1}),
        json!({"peri.eventSchema":"2"}),
        json!({"peri.eventSchema":null}),
        json!({"peri.eventSchema":2.5}),
    ]
    .into_iter()
    .enumerate()
    {
        write_line(&mut input, &json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":{
            "protocolVersion":2,"info":{"name":"test","version":"1"},"capabilities":{"_meta":meta}
        }}).to_string()).await;
        let response: Value = serde_json::from_str(&read_line(&mut output).await).unwrap();
        assert_eq!(response["id"], id);
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(
            response["error"]["data"],
            json!({"reason":"unsupported_peri_event_schema","supported":[2]})
        );
    }
    send_initialize(&mut input, &mut output).await;
    await_server_exit(task, input).await;
}

#[tokio::test]
async fn stdio_terminal_idle_carries_pending_continuation_only_after_schema_two_negotiation() {
    for declared in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (cfg, _server, _mock) = mock_config(&tmp).await;
        let (transport, mut input, mut output) = duplex_transport();
        let wire =
            super::super::v2::V2Stdio::new(Arc::new(transport), Arc::clone(&cfg.permission_mode));
        let task = tokio::spawn(host::run_acp_server(Arc::new(wire), cfg));
        let meta = if declared {
            json!({"peri.userInputQueue":true,"peri.eventSchema":2})
        } else {
            json!({})
        };
        let result = send_request_and_read_result(&mut input, &mut output, 1, "initialize", json!({
            "protocolVersion":2,"info":{"name":"test","version":"1"},"capabilities":{"_meta":meta},
        })).await;
        assert_eq!(
            result["capabilities"]["_meta"]["peri.eventSchema"].as_u64(),
            declared.then_some(2)
        );
        let session = send_request_and_read_result(
            &mut input,
            &mut output,
            2,
            "session/new",
            json!({"cwd":tmp.path()}),
        )
        .await;
        let sid = &session["sessionId"];
        for (id, replay_from) in [(10, Value::Null), (11, json!({"type":"start"}))] {
            write_line(
                &mut input,
                &json!({"jsonrpc":"2.0","id":id,"method":"session/resume","params":{
                    "sessionId":sid,"cwd":tmp.path(),"replayFrom":replay_from,
                }})
                .to_string(),
            )
            .await;
            let mut snapshot = false;
            loop {
                let message: Value = serde_json::from_str(&read_line(&mut output).await).unwrap();
                if message["id"] == id {
                    assert!(message.get("error").is_none(), "{message}");
                    break;
                }
                let params = &message["params"];
                if params["update"]["state"] == "idle" {
                    assert_eq!(params["sessionId"], *sid);
                    assert!(params["update"].get("stopReason").is_none());
                    assert!(params["_meta"].get("peri.pendingContinuation").is_none());
                    snapshot = true;
                }
            }
            assert!(snapshot);
        }
        for (id, method) in [
            (3, "_peri/attempt".to_owned()),
            (4, ["_peri", "turn"].join("/")),
        ] {
            write_line(
                &mut input,
                &json!({"jsonrpc":"2.0","id":id,"method":method,"params":{"sessionId":sid}})
                    .to_string(),
            )
            .await;
            loop {
                let message: Value = serde_json::from_str(&read_line(&mut output).await).unwrap();
                if message["id"] == id {
                    assert_eq!(message["error"]["code"], -32601);
                    break;
                }
                assert!(message["method"].is_string(), "{message}");
            }
        }
        write_line(
            &mut input,
            &json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":{
                "sessionId":sid,"prompt":[{"type":"text","text":"check stdio"}],
            }})
            .to_string(),
        )
        .await;
        let mut running = false;
        let mut idle = false;
        let mut acknowledged = false;
        while !(idle && acknowledged) {
            let message: Value = serde_json::from_str(&read_line(&mut output).await).unwrap();
            if message["id"] == 5 {
                assert!(message["result"]["messageId"].is_string(), "{message}");
                acknowledged = true;
                continue;
            }
            let params = &message["params"];
            match params["update"]["state"].as_str() {
                Some("running") if params["update"]["sessionUpdate"] == "state_update" => {
                    assert_eq!(
                        params["_meta"]["peri.runKind"].as_str(),
                        declared.then_some("execution")
                    );
                    running = true;
                }
                Some("idle") if params["update"].get("stopReason").is_some() => {
                    assert!(running, "必须先发 running");
                    assert_eq!(
                        params["_meta"]["peri.pendingContinuation"].as_bool(),
                        declared.then_some(false)
                    );
                    idle = true;
                }
                _ => {}
            }
        }
        assert!(running && idle, "stdio 必须实际发送成对的状态帧");
        await_server_exit(task, input).await;
    }
}
