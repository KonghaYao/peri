use super::{AcpEvent, AcpNotification, AcpTuiClient, mpsc};
use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::IncomingMessage;
use serde_json::json;
#[tokio::test]
async fn pump_accepts_only_structured_agent_events() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, tx, mut rx) = AcpTuiClient::new(transport);
    client.lifecycle.force_stable("s1", false);
    client.spawn_pump(tx);
    let failure = |message: &str| {
        json!(AcpEvent::AgentExecutionFailed {
            message: message.into()
        })
    };
    let event = failure("first");
    for params in [
        json!({"event": event}),
        json!({"sessionId": "s1"}),
        json!({"sessionId": "s1", "event": event.to_string()}),
        json!({"sessionId": "s1", "event": ["agent_execution_failed", {"message": "first"}]}),
        json!({"sessionId": "s1", "event": event}),
        json!({"sessionId": "s1", "event": failure("next")}),
    ] {
        server
            .send_notification("peri/agent_event", params)
            .await
            .expect("send event fixture");
    }
    for expected in ["first", "next"] {
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("receive structured event"),
            Some(AcpNotification::AgentEvent {
                session_id,
                event: AcpEvent::AgentExecutionFailed { message },
            }) if session_id == "s1" && message == expected
        ));
    }
    client.close();
}

#[tokio::test]
async fn pump_matches_idle_terminal_with_request_metadata() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, tx, mut rx) = AcpTuiClient::new(transport);
    client.lifecycle.force_stable("s1", false);
    client.spawn_pump(tx);
    server
        .send_notification(
            "session/update",
            json!({
                "sessionId": "s1",
                "update": {"sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled"},
                "_meta": {"peri.requestId": "rid-1"},
            }),
        )
        .await
        .expect("send idle state update");
    assert!(matches!(
        rx.recv().await,
        Some(AcpNotification::AgentDone { session_id, stop_reason, request_id: Some(request_id), pending_continuation: false })
            if session_id == "s1" && stop_reason == "cancelled" && request_id == "rid-1"
    ));
    client.close();
}

#[tokio::test]
async fn pump_ignores_nonterminal_snapshots_and_accepts_idle_without_request_id() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, tx, mut rx) = AcpTuiClient::new(transport);
    client.lifecycle.force_stable("s1", false);
    client.spawn_pump(tx);
    for update in [
        json!({"sessionUpdate":"state_update", "state":"running"}),
        json!({"sessionUpdate":"state_update", "state":"requires_action"}),
        json!({"sessionUpdate":"state_update", "state":"idle"}),
        json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":null}),
        json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":false}),
    ] {
        server
            .send_notification("session/update", json!({"sessionId":"s1", "update":update}))
            .await
            .expect("send state snapshot");
        assert!(matches!(
            rx.recv().await,
            Some(AcpNotification::SessionUpdate { params, .. }) if params["update"] == update
        ));
    }
    server
        .send_notification(
            "session/update",
            json!({
                "sessionId":"s1",
                "update":{"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"},
                "_meta":{"peri.pendingContinuation":true},
            }),
        )
        .await
        .expect("send completed turn");
    assert!(matches!(
        rx.recv().await,
        Some(AcpNotification::AgentDone { session_id, stop_reason, request_id: None, pending_continuation: true })
            if session_id == "s1" && stop_reason == "end_turn"
    ));
    client.close();
}

// ── M3 回归：已删除会话的延迟通知必须被过滤 ──────────────────────────────

/// 复现"幽灵播放"场景：current_session_id=None（删除当前会话后）时，
/// 黑名单中的会话事件必须被 drop——None 放行语义只服务于首次连接初始化。
#[tokio::test]
async fn test_pump_drops_events_from_deleted_session_when_current_none() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, mut notification_rx) = AcpTuiClient::new(client_transport);
    client.spawn_pump(notification_tx);
    // 删除会话（模拟：current 置 None + 黑名单插入）
    client.lifecycle.mark_deleted("deleted-sess");
    // 已删除会话的残流通知（agent_event 和会话终态）
    server_transport
        .send_notification(
            "peri/agent_event",
            json!({
                "sessionId": "deleted-sess",
                "event": AcpEvent::StateSnapshot { messages: Vec::new() },
            }),
        )
        .await
        .expect("send state snapshot from deleted session");
    server_transport
        .send_notification(
            "session/update",
            json!({
                "sessionId": "deleted-sess",
                "update": {"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"},
            }),
        )
        .await
        .expect("pump drops events from deleted session when current none: fixture task and request must complete successfully");
    // 无事件应到达 UI
    match tokio::time::timeout(
        std::time::Duration::from_millis(200),
        notification_rx.recv(),
    )
    .await
    {
        Err(_) => {} // 超时 = 全部被过滤 ✓
        Ok(Some(other)) => panic!("已删除会话的事件不应回写 UI: {other:?}"),
        Ok(None) => panic!("pump 意外退出"),
    }
}

/// 黑名单不误伤：current=None 时未删除会话的初始化通知仍正常放行。
#[tokio::test]
async fn test_pump_still_forwards_init_notifications_when_current_none() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, mut notification_rx) = AcpTuiClient::new(client_transport);
    client.lifecycle.force_stable("s-init", false);
    client.spawn_pump(notification_tx);
    server_transport
        .send_notification(
            "session/update",
            json!({ "sessionId": "s-init", "commands": [] }),
        )
        .await
        .expect("pump still forwards init notifications when current none: fixture task and request must complete successfully");
    match notification_rx.recv().await.expect("pump still forwards init notifications when current none: fixture task and request must complete successfully") {
        AcpNotification::SessionUpdate { session_id, .. } => {
            assert_eq!(session_id, "s-init");
        }
        other => panic!("初始化通知应放行, got {other:?}"),
    }
}

/// delete_session 完整链路：服务端响应后，current 清空 + 黑名单记录，
/// 该会话后续事件被过滤。
#[tokio::test]
async fn test_delete_session_clears_current_and_blacklists() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, mut notification_rx) = AcpTuiClient::new(client_transport);
    client.spawn_pump(notification_tx);
    // 先构造"当前会话"状态（等价于 new_session 成功后）
    client.lifecycle.force_stable("sess-1", false);
    // server 端响应 session/delete（标准空对象）
    let server_transport = std::sync::Arc::new(server_transport);
    let server_tx_for_task = server_transport.clone();
    let server = tokio::spawn(async move {
        let msg = server_tx_for_task.recv().await.expect("delete session clears current and blacklists: fixture task and request must complete successfully");
        let IncomingMessage::Request { id, method, params } = msg else {
            panic!("expected request, got {msg:?}");
        };
        assert_eq!(method, "session/delete");
        assert_eq!(
            params.get("sessionId").and_then(|v| v.as_str()),
            Some("sess-1")
        );
        server_tx_for_task
            .send_response(id, Ok(serde_json::json!({})))
            .await
            .expect("delete session clears current and blacklists: fixture task and request must complete successfully");
    });
    client
        .delete_session("sess-1")
        .await
        .expect("delete 应成功");
    server.await.expect("delete session clears current and blacklists: fixture task and request must complete successfully");
    assert!(
        client.current_session_id().is_none(),
        "删除当前会话后 current_session_id 应清空"
    );
    assert!(
        !client.lifecycle.is_current_session("sess-1"),
        "删除的会话应记入黑名单"
    );
    // 已删除会话的残流被过滤
    server_transport
        .send_notification(
            "session/update",
            json!({
                "sessionId": "sess-1",
                "update": {"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"},
            }),
        )
        .await
        .expect("delete session clears current and blacklists: fixture task and request must complete successfully");
    match tokio::time::timeout(
        std::time::Duration::from_millis(200),
        notification_rx.recv(),
    )
    .await
    {
        Err(_) => {}
        Ok(Some(other)) => panic!("已删除会话的事件不应回写 UI: {other:?}"),
        Ok(None) => panic!("pump 意外退出"),
    }
}

/// [回归测试] prompt 的成功 RPC 响应仍须保留业务终态，不能丢弃 max_tokens。
#[tokio::test]
async fn test_prompt_with_response_preserves_stop_reason() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _notification_rx) = AcpTuiClient::new(client_transport);
    client.lifecycle.force_stable("s1", false);
    client.spawn_pump(notification_tx);
    let server = tokio::spawn(async move {
        let IncomingMessage::Request { id, method, .. } = server_transport.recv().await.expect("prompt with response preserves stop reason: fixture task and request must complete successfully")
        else {
            panic!("应收到 prompt 请求");
        };
        assert_eq!(method, "_peri/attempt");
        server_transport
            .send_response(id, Ok(json!({"stopReason": "max_tokens"})))
            .await
            .expect("prompt with response preserves stop reason: fixture task and request must complete successfully");
    });
    let response = client
        .prompt_with_response(
            &peri_acp_types::messages::MessageContent::text("hello"),
            None,
        )
        .await
        .expect("prompt with response preserves stop reason: fixture task and request must complete successfully");
    assert_eq!(
        response.stop_reason,
        agent_client_protocol_schema::v2::StopReason::MaxTokens
    );
    server.await.expect("prompt with response preserves stop reason: fixture task and request must complete successfully");
    client.close();
}

#[tokio::test]
async fn test_prompt_with_response_rejects_missing_stop_reason_and_releases_lease() {
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _notification_rx) = AcpTuiClient::new(client_transport);
    client.lifecycle.force_stable("s1", false);
    client.spawn_pump(notification_tx);
    let server = tokio::spawn(async move {
        for response in [json!({}), json!({"stopReason": "end_turn"})] {
            let IncomingMessage::Request { id, method, .. } =
                server_transport.recv().await.expect("prompt with response rejects missing stop reason and releases lease: fixture task and request must complete successfully")
            else {
                panic!("应收到 prompt 请求");
            };
            assert_eq!(method, "_peri/attempt");
            server_transport
                .send_response(id, Ok(response))
                .await
                .expect("prompt with response rejects missing stop reason and releases lease: fixture task and request must complete successfully");
        }
    });
    let content = peri_acp_types::messages::MessageContent::text("hello");
    let error = client
        .prompt_with_response(&content, None)
        .await
        .expect_err("prompt with response rejects missing stop reason and releases lease: the invalid fixture must be rejected");
    assert!(error.to_string().contains("invalid _peri/attempt response"));
    let response = client.prompt_with_response(&content, None).await.expect("prompt with response rejects missing stop reason and releases lease: fixture task and request must complete successfully");
    assert_eq!(
        response.stop_reason,
        agent_client_protocol_schema::v2::StopReason::EndTurn
    );
    server.await.expect("prompt with response rejects missing stop reason and releases lease: fixture task and request must complete successfully");
    client.close();
}

/// [上传式附件回归] 图片块必须原样进入 `_peri/attempt` 的 `message.content`。
///
/// TUI 的剪贴板图片不再落盘、不再经 `@image <path>` 文本，全部依赖这条 wire
/// 形态上行；任何把 content 降级为字符串（或丢弃 block）的改动都会在此失败。
#[tokio::test]
async fn test_prompt_carries_image_blocks_on_the_wire() {
    use peri_acp_types::messages::{ContentBlock, MessageContent};
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _notification_rx) = AcpTuiClient::new(client_transport);
    client.lifecycle.force_stable("s1", false);
    client.spawn_pump(notification_tx);
    let content = MessageContent::blocks(vec![
        ContentBlock::text("看这张图"),
        ContentBlock::image_base64("image/png", "AQID"),
    ]);
    let expected = content.clone();
    let server = tokio::spawn(async move {
        let IncomingMessage::Request {
            id, method, params, ..
        } = server_transport.recv().await.expect("prompt carries image blocks on the wire: fixture task and request must complete successfully")
        else {
            panic!("应收到 prompt 请求");
        };
        assert_eq!(method, "_peri/attempt");
        let wire = params
            .pointer("/message/content")
            .expect("message.content 必须存在于 wire 参数");
        assert!(
            wire.is_array(),
            "blocks 形态必须是数组（不得降级为字符串）: {wire}"
        );
        let decoded: MessageContent = serde_json::from_value(wire.clone()).expect(
            "prompt carries image blocks on the wire: fixture JSON must match the expected schema",
        );
        assert_eq!(decoded, expected, "图片块必须逐字保留");
        assert!(
            matches!(
                decoded.content_blocks().as_slice(),
                [_, ContentBlock::Image { .. }]
            ),
            "第二个块必须是 image: {decoded:?}"
        );
        server_transport
            .send_response(id, Ok(json!({"stopReason": "end_turn"})))
            .await
            .expect("prompt carries image blocks on the wire: fixture task and request must complete successfully");
    });
    client.prompt(&content, None).await.expect("prompt carries image blocks on the wire: fixture task and request must complete successfully");
    server.await.expect("prompt carries image blocks on the wire: fixture task and request must complete successfully");
    client.close();
}

/// [F05] 通知队列满时必须显式关闭连接：不得静默丢弃、也不得让 pump
/// 在持有 operation gate 时无限等待。
#[tokio::test]
async fn notification_queue_overflow_closes_transport() {
    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (tx, _rx) = mpsc::channel(1);
    assert!(super::pump::deliver_or_close(
        &transport,
        &tx,
        AcpNotification::Other {
            msg: "first".into()
        }
    ));
    assert!(
        !super::pump::deliver_or_close(
            &transport,
            &tx,
            AcpNotification::Other {
                msg: "overflow".into()
            }
        ),
        "满队列必须报告失败"
    );
    assert!(
        transport
            .send_notification("after/overflow", json!({}))
            .await
            .is_err(),
        "满队列后连接必须关闭"
    );
}

#[tokio::test]
async fn stray_history_load_completed_notification_is_ignored_without_closing() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, tx, mut rx) = AcpTuiClient::new_interactive(transport);
    client.spawn_pump(tx);
    let params = json!({"sessionId": "s", "loadGeneration": "g"});
    let sent = server.send_notification("peri/history_load_completed", params);
    sent.await.expect("send stray");
    let AcpNotification::Other { msg } = rx.recv().await.expect("stray delivered") else {
        panic!("stray notification must be Other");
    };
    assert!(msg.contains("peri/history_load_completed"), "method: {msg}");
    let sent = server.send_notification("test/unbuffered-barrier", json!({}));
    sent.await.expect("open");
    let next = rx.recv().await.expect("follow-up delivered");
    assert!(matches!(next, AcpNotification::Other { .. }));
    client.close();
}
