use crate::host::requests::tests::MockTransport;
use peri_acp_types::session::SESSION_INPUT_CLOSING_REASON;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn session_io_preparation_rejects_mutations_during_close_but_allows_snapshot() {
    let temporary = tempfile::TempDir::new().unwrap();
    let (cfg, mut states, session_id) =
        crate::host::requests::tests::user_input_tests::make_user_input_session(&temporary).await;
    states.get_mut(&session_id).unwrap().closing = true;
    let params = json!({"sessionId": session_id});
    for method in [
        "session/input/enqueue",
        "session/input/dispatch",
        "session/input/takeback",
    ] {
        let error = crate::host::requests::session_io::prepare(method, &params, &cfg, &states)
            .err()
            .unwrap();
        assert_eq!(error.code, -32010, "{method}");
        assert_eq!(error.message, "Session is closing", "{method}");
        assert_eq!(
            error.data,
            Some(json!({"reason": SESSION_INPUT_CLOSING_REASON})),
            "{method} 必须携带稳定关闭标记"
        );
    }
    assert!(crate::host::requests::session_io::prepare(
        "session/input/snapshot",
        &params,
        &cfg,
        &states
    )
    .is_ok());
    // 非输入变更的关闭拒绝保持裸 -32010，不能误用输入关闭标记。
    let error =
        crate::host::requests::session_io::prepare("_peri/cron_activity", &params, &cfg, &states)
            .err()
            .unwrap();
    assert_eq!(error.code, -32010);
    assert_eq!(error.data, None);
    let error = crate::host::requests::session_io::prepare(
        "session/input/enqueue",
        &json!({"sessionId": "missing"}),
        &cfg,
        &states,
    )
    .err()
    .unwrap();
    assert_eq!(error.code, -32602);
    assert_eq!(error.message, "session not found");
    assert_eq!(error.data, None);
}

#[tokio::test]
async fn session_io_request_dispatch_marks_only_input_mutations_during_close() {
    let temporary = tempfile::TempDir::new().unwrap();
    let (cfg, mut states, session_id) =
        crate::host::requests::tests::user_input_tests::make_user_input_session(&temporary).await;
    states.get_mut(&session_id).unwrap().closing = true;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let params = json!({"sessionId": session_id});
    for method in [
        "session/input/enqueue",
        "session/input/dispatch",
        "session/input/takeback",
    ] {
        let error =
            crate::host::requests::handle_request(method, &params, &cfg, &mut states, &transport)
                .await
                .unwrap_err();
        assert_eq!(error.code, -32010, "{method}");
        assert_eq!(error.message, "Session is closing", "{method}");
        assert_eq!(
            error.data,
            Some(json!({"reason": SESSION_INPUT_CLOSING_REASON})),
            "{method} 必须携带稳定关闭标记"
        );
    }
    // 其它变更仍只返回原有 -32010，不能套用输入关闭标记。
    let error = crate::host::requests::handle_request(
        "session/rewind",
        &params,
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, -32010);
    assert_eq!(error.message, "Session is closing");
    assert_eq!(error.data, None);
}

#[tokio::test]
async fn removed_execution_protocols_are_unsupported() {
    let temporary = tempfile::TempDir::new().unwrap();
    let (cfg, mut states, session_id) =
        crate::host::requests::tests::user_input_tests::make_user_input_session(&temporary).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    for method in [
        "session/control",
        "session/control/state",
        "session/control/resolve",
        "session/work/query",
        "session/work/resolve",
        "session/execute",
        "session/execute/resolve",
    ] {
        let error = crate::host::requests::handle_request(
            method,
            &json!({"sessionId":session_id}),
            &cfg,
            &mut states,
            &transport,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, -32601, "{method}");
    }
}

/// 关闭闸门优先解析已有命令回执：同 `commandId` 的重试必须命中既有回执，
/// 不能把可能已受理的输入误判为确定的关闭拒绝。
#[tokio::test]
async fn closing_gate_replays_existing_command_receipt_before_rejecting() {
    let temporary = tempfile::TempDir::new().unwrap();
    let (cfg, mut states, session_id) =
        crate::host::requests::tests::user_input_tests::make_user_input_session(&temporary).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let snapshot = crate::host::requests::handle_request(
        "session/input/snapshot",
        &json!({"sessionId": session_id}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    let generation = snapshot["generation"].as_str().unwrap().to_owned();
    let mailbox = cfg
        .session_manager
        .user_input_mailbox_for(&session_id)
        .expect("snapshot must create mailbox");
    mailbox
        .attach_external_attempt(tokio_util::sync::CancellationToken::new(), false)
        .await
        .expect("mailbox must accept external attempt");
    let input_id = "00000000-0000-0000-0000-000000000031";
    let request = json!({
        "sessionId": session_id,
        "generation": generation,
        "commandId": format!("closing-{input_id}"),
        "inputId": input_id,
        "content": "已受理的重试",
        "originalDraft": "已受理的重试",
    });
    let accepted = crate::host::requests::handle_request(
        "session/input/enqueue",
        &request,
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(accepted["results"][0]["inputId"], input_id);
    states.get_mut(&session_id).unwrap().closing = true;
    mailbox.invalidate();

    let replayed = crate::host::requests::handle_request(
        "session/input/enqueue",
        &request,
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .expect("已受理命令的重试必须命中既有回执而不是关闭拒绝");
    assert_eq!(replayed["results"][0]["inputId"], input_id);
    let fresh = json!({
        "sessionId": session_id,
        "generation": generation,
        "commandId": "closing-fresh-command",
        "inputId": "00000000-0000-0000-0000-000000000032",
        "content": "关闭后的新输入",
        "originalDraft": "关闭后的新输入",
    });
    let error = crate::host::requests::handle_request(
        "session/input/enqueue",
        &fresh,
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, -32010);
    assert_eq!(
        error.data,
        Some(json!({"reason": SESSION_INPUT_CLOSING_REASON}))
    );
    assert!(
        crate::host::requests::session_io::prepare(
            "session/input/enqueue",
            &request,
            &cfg,
            &states
        )
        .is_ok(),
        "既有命令回执的重试必须在准备阶段放行"
    );
    let error =
        crate::host::requests::session_io::prepare("session/input/enqueue", &fresh, &cfg, &states)
            .err()
            .expect("新命令必须被关闭闸门拒绝");
    assert_eq!(error.code, -32010);
    assert_eq!(
        error.data,
        Some(json!({"reason": SESSION_INPUT_CLOSING_REASON}))
    );
}
