use super::{
    AcpEvent, AcpNotification, AcpTuiClient, DispatchUserInputsRequest, EnqueueUserInputRequest,
    Ordering,
};

use peri_acp::transport::types::IncomingMessage;
use serde_json::json;

fn make_snapshot() -> serde_json::Value {
    json!({"sessionId":"s","generation":"g","revision":1,"items":[]})
}

#[tokio::test]
#[serial_test::serial]
async fn test_user_input_capability_requires_explicit_server_support() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _) = AcpTuiClient::new(client_transport);
    client.spawn_pump(notification_tx);
    let server = tokio::spawn(async move {
        let IncomingMessage::Request { id, method, .. } = server_transport.recv().await.expect("user input capability requires explicit server support: fixture task and request must complete successfully")
        else {
            panic!("应收到 initialize");
        };
        assert_eq!(method, "initialize", "应先协商能力");
        server_transport
            .send_response(
                id,
                Ok(json!({"protocolVersion": 2, "capabilities":{"_meta":{"peri.extensions":true, "peri.eventSchema":2, "peri.userInputQueue":true}}})),
            )
            .await
            .expect("user input capability requires explicit server support: fixture task and request must complete successfully");
    });
    client.register_ui_commands(&[]).await.expect("user input capability requires explicit server support: fixture task and request must complete successfully");
    assert!(
        client.supports_user_input_queue(),
        "只有服务端明确支持才启用新队列"
    );
    server.await.expect("user input capability requires explicit server support: fixture task and request must complete successfully");
    client.close();
}

#[tokio::test]
#[serial_test::serial]
async fn test_queue_capability_requires_echo() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _) = AcpTuiClient::new(client_transport);
    client.spawn_pump(notification_tx);
    let server = tokio::spawn(async move {
        let IncomingMessage::Request { id, .. } = server_transport.recv().await.expect(
            "queue capability requires echo: fixture task and request must complete successfully",
        ) else {
            panic!("应收到 initialize");
        };
        server_transport
            .send_response(id, Ok(json!({"protocolVersion": 2, "capabilities":{"_meta":{"peri.extensions":true, "peri.eventSchema":2}}})))
            .await
            .expect("queue capability requires echo: fixture task and request must complete successfully");
    });
    client.register_ui_commands(&[]).await.expect(
        "queue capability requires echo: fixture task and request must complete successfully",
    );
    assert!(
        !client.supports_user_input_queue(),
        "缺少能力不能猜测支持或双发"
    );
    server.await.expect(
        "queue capability requires echo: fixture task and request must complete successfully",
    );
    client.close();
}

#[tokio::test]
#[serial_test::serial]
async fn test_plugin_selection_capability_requires_explicit_server_echo() {
    for (mut agent_meta, expected) in [
        (json!({"peri.userInputQueue": true}), false),
        (
            json!({
                "peri.userInputQueue": true,
                "peri.userInputQueue.pluginSelections": true,
            }),
            true,
        ),
    ] {
        agent_meta["peri.extensions"] = json!(true);
        agent_meta["peri.eventSchema"] = json!(2);
        let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
        let (client, notification_tx, _) = AcpTuiClient::new(client_transport);
        client.spawn_pump(notification_tx);
        let server = tokio::spawn(async move {
            let IncomingMessage::Request { id, method, params } =
                server_transport.recv().await.expect(
                    "plugin selection capability requires explicit server echo: fixture request",
                )
            else {
                panic!("应收到 initialize");
            };
            assert_eq!(method, "initialize");
            assert_eq!(
                params["capabilities"]["_meta"]["peri.userInputQueue.pluginSelections"],
                json!(true),
                "TUI 必须显式请求子能力，不能只凭队列能力发送 pluginSelections"
            );
            server_transport
                .send_response(
                    id,
                    Ok(json!({"protocolVersion": 2, "capabilities": {"_meta": agent_meta}})),
                )
                .await
                .expect(
                    "plugin selection capability requires explicit server echo: fixture response",
                );
        });
        client
            .register_ui_commands(&[])
            .await
            .expect("plugin selection capability requires explicit server echo: initialize");
        assert!(client.supports_user_input_queue());
        assert_eq!(
            client.supports_plugin_selections(),
            expected,
            "只有服务端明确回显子能力才允许发送 pluginSelections"
        );
        server
            .await
            .expect("plugin selection capability requires explicit server echo: fixture task");
        client.close();
    }
}

/// 直接 prompt 路径的 wire 形态：选择按 `{pluginId}` 数组发送，空集合不写字段。
#[tokio::test]
async fn test_prompt_in_session_writes_plugin_selections_wire_shape() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _) = AcpTuiClient::new(client_transport);
    client.force_stable_for_test("s", false);
    client.spawn_pump(notification_tx);
    let identity = client
        .stable_session_identity()
        .expect("prompt wire test requires a stable session");
    let server = tokio::spawn(async move {
        let IncomingMessage::Request { id, method, params } = server_transport
            .recv()
            .await
            .expect("prompt in session writes plugin selections wire shape: fixture request")
        else {
            panic!("应收到 prompt");
        };
        assert_eq!(method, "_peri/attempt");
        assert_eq!(
            params["pluginSelections"],
            json!([{"pluginId": "alpha"}, {"pluginId": "beta@market"}]),
            "选择必须以 pluginId 数组进入 prompt wire"
        );
        server_transport
            .send_response(id, Ok(json!({"stopReason": "end_turn"})))
            .await
            .expect("prompt in session writes plugin selections wire shape: fixture response");
    });
    client
        .prompt_in_session(
            &peri_acp_types::messages::MessageContent::text("hello"),
            None,
            &identity,
            &[
                peri_acp_types::session::PluginSelection::new("alpha"),
                peri_acp_types::session::PluginSelection::new("beta@market"),
            ],
        )
        .await
        .expect("prompt with selections must be accepted");
    server.await.expect("prompt wire fixture task");
    client.close();
}

#[tokio::test]
async fn test_user_input_enqueue_preserves_wire_identity_and_raw_draft() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _) = AcpTuiClient::new(client_transport);
    client.force_stable_for_test("s", false);
    client.spawn_pump(notification_tx);
    let server = tokio::spawn(async move {
        let IncomingMessage::Request { id, method, params } =
            server_transport.recv().await.expect("user input enqueue preserves wire identity and raw draft: fixture task and request must complete successfully")
        else {
            panic!("应收到 enqueue");
        };
        assert_eq!(method, "session/input/enqueue", "输入必须走专用准入");
        assert_eq!(params["generation"], "g", "必须绑定服务端实例");
        assert_eq!(params["commandId"], "c", "重试使用稳定命令身份");
        assert_eq!(params["inputId"], "i", "输入身份原样透传");
        assert_eq!(
            params["originalDraft"], "  中文\n@image /tmp/a.png\n",
            "原稿不能 trim"
        );
        server_transport.send_response(id, Ok(json!({"snapshot":make_snapshot(),"results":[{"inputId":"i","state":"queued"}]}))).await.expect("user input enqueue preserves wire identity and raw draft: fixture task and request must complete successfully");
    });
    let receipt = client
        .enqueue_user_input(&EnqueueUserInputRequest {
            session_id: "s".into(),
            generation: "g".into(),
            command_id: "c".into(),
            input_id: "i".into(),
            content: peri_acp_types::messages::MessageContent::text("  中文\n@image /tmp/a.png\n"),
            original_draft: "  中文\n@image /tmp/a.png\n".into(),
            plugin_selections: Vec::new(),
        })
        .await
        .expect("user input enqueue preserves wire identity and raw draft: fixture task and request must complete successfully");
    assert_eq!(receipt.results[0].input_id, "i", "回执应保留输入身份");
    server.await.expect("user input enqueue preserves wire identity and raw draft: fixture task and request must complete successfully");
    client.close();
}

#[tokio::test]
async fn test_user_input_control_does_not_wait_for_long_prompt() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _) = AcpTuiClient::new(client_transport);
    client.force_stable_for_test("s", false);
    client.spawn_pump(notification_tx);
    let prompt_client = client.clone();
    let prompt = tokio::spawn(async move {
        prompt_client
            .prompt(
                &peri_acp_types::messages::MessageContent::text("work"),
                Some("run".into()),
            )
            .await
    });
    let IncomingMessage::Request {
        id: prompt_id,
        method,
        ..
    } = server_transport.recv().await.expect("user input control does not wait for long prompt: fixture task and request must complete successfully")
    else {
        panic!("应收到 prompt");
    };
    assert_eq!(method, "_peri/attempt", "先保持现有 prompt 在途");
    let server = tokio::spawn(async move {
        let IncomingMessage::Request { id, method, params } =
            server_transport.recv().await.expect("user input control does not wait for long prompt: fixture task and request must complete successfully")
        else {
            panic!("应收到 dispatch");
        };
        assert_eq!(
            method, "session/input/dispatch",
            "在途 prompt 不应阻塞控制请求"
        );
        assert_eq!(params["inputIds"], json!(["b"]), "只发送选择的 B");
        server_transport
            .send_response(id, Ok(json!({"snapshot":make_snapshot(),"results":[]})))
            .await
            .expect("user input control does not wait for long prompt: fixture task and request must complete successfully");
        server_transport
            .send_response(prompt_id, Ok(json!({})))
            .await
            .expect("user input control does not wait for long prompt: fixture task and request must complete successfully");
    });
    let request = DispatchUserInputsRequest {
        session_id: "s".into(),
        generation: "g".into(),
        command_id: "c".into(),
        input_ids: vec!["b".into()],
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.dispatch_user_inputs(&request),
    )
    .await
    .expect("控制请求应在 prompt 完成前响应")
    .expect("user input control does not wait for long prompt: fixture task and request must complete successfully");
    prompt.await.expect("user input control does not wait for long prompt: fixture task and request must complete successfully").expect("user input control does not wait for long prompt: fixture task and request must complete successfully");
    server.await.expect("user input control does not wait for long prompt: fixture task and request must complete successfully");
    client.close();
}

#[tokio::test]
async fn test_user_input_command_does_not_migrate_to_new_session() {
    let (client_transport, _server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(client_transport);
    client.force_stable_for_test("new", false);
    let error = client.user_input_snapshot("old").await.expect_err(
        "user input command does not migrate to new session: the invalid fixture must be rejected",
    );
    assert_eq!(error.code, -32602, "会话切换后旧命令必须明确拒绝");
    client.close();
}

#[tokio::test]
#[serial_test::serial]
async fn test_user_input_load_binds_snapshot_before_live_delivery() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, mut notifications) = AcpTuiClient::new(client_transport);
    client.user_input_queue.store(true, Ordering::Release);
    client.spawn_pump(notification_tx);
    let loader = client.clone();
    let loading = tokio::spawn(async move { loader.load_session("s", "/tmp", None).await });
    let IncomingMessage::Request { id, method, .. } = server_transport.recv().await.expect("user input load binds snapshot before live delivery: fixture task and request must complete successfully") else {
        panic!("应收到 load");
    };
    assert_eq!(method, "session/resume", "先加载同一会话");
    server_transport
        .send_response(id, Ok(json!({})))
        .await
        .expect("user input load binds snapshot before live delivery: fixture task and request must complete successfully");
    let IncomingMessage::Request {
        id: snapshot_id,
        method,
        ..
    } = server_transport.recv().await.expect("user input load binds snapshot before live delivery: fixture task and request must complete successfully")
    else {
        panic!("load 必须在释放边界前查询实例");
    };
    assert_eq!(
        method, "session/input/snapshot",
        "能力已协商时必须绑定服务端实例"
    );
    server_transport
        .send_notification(
            "peri/agent_event",
            json!({
                "sessionId": "s",
                "event": AcpEvent::UserInputDelivered {
                    generation: "g".into(),
                    input_id: "a".into(),
                    content: peri_acp_types::messages::MessageContent::text("queued"),
                },
            }),
        )
        .await
        .expect("send queued input while loading the snapshot");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), notifications.recv())
            .await
            .is_err(),
        "快照绑定前的实时输入必须留在接收顺序中等待"
    );
    let mut snapshot = make_snapshot();
    snapshot["activeRequestId"] = json!("run");
    server_transport
        .send_response(snapshot_id, Ok(snapshot))
        .await
        .expect("user input load binds snapshot before live delivery: fixture task and request must complete successfully");
    assert_eq!(
        loading.await.expect("user input load binds snapshot before live delivery: the fixture operation must finish without an inner failure").expect("user input load binds snapshot before live delivery: the fixture operation must finish without an inner failure"),
        "s",
        "受信绑定后才完成 load"
    );
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), notifications.recv())
        .await
        .expect("user input load binds snapshot before live delivery: fixture task and request must complete successfully")
        .expect("user input load binds snapshot before live delivery: fixture task and request must complete successfully");
    assert!(
        matches!(first, AcpNotification::AgentEvent { event:AcpEvent::UserInputRunStarted { request_id, .. }, .. } if request_id == "run"),
        "必须先恢复运行 owner，再允许实时消息通过"
    );
    let second = tokio::time::timeout(std::time::Duration::from_secs(2), notifications.recv())
        .await
        .expect("user input load binds snapshot before live delivery: fixture task and request must complete successfully")
        .expect("user input load binds snapshot before live delivery: fixture task and request must complete successfully");
    assert!(
        matches!(second, AcpNotification::AgentEvent { event:AcpEvent::UserInputDelivered { input_id, .. }, .. } if input_id == "a"),
        "绑定期间到达的 canonical 消息不能丢失"
    );
    client.close();
}

#[tokio::test]
async fn test_user_input_stop_preserves_managed_run_identity_on_wire() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(client_transport);
    client.force_stable_for_test("s", false);
    client.user_input_queue.store(true, Ordering::Release);
    let (_, local_generation) = client.lifecycle.stable_identity().expect("user input stop preserves managed run identity on wire: the stable_identity fixture operation uses valid inputs");
    assert!(
        client
            .lifecycle
            .bind_user_input_generation("s", local_generation, "g"),
        "应绑定实例"
    );
    assert!(
        client
            .lifecycle
            .open_execution("s", "g", "run", true)
            .is_some(),
        "应打开实际执行标记"
    );
    client.cancel().await.expect("user input stop preserves managed run identity on wire: fixture task and request must complete successfully");
    let IncomingMessage::Notification { method, params } = server_transport.recv().await.expect("user input stop preserves managed run identity on wire: fixture task and request must complete successfully")
    else {
        panic!("应收到 cancel 通知");
    };
    assert_eq!(method, "session/cancel");
    assert_eq!(
        params,
        json!({"sessionId":"s","_meta":{"peri.generation":"g","peri.requestId":"run"}}),
        "Stop 必须在退役本地 marker 之前保存目标身份，避免取消后续 run"
    );
    assert!(
        client.lifecycle.active_execution(false).is_none(),
        "Stop 后本地 owner 应退役"
    );
    client.close();
}

use peri_acp::transport::AcpTransport;
