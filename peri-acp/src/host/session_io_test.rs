use crate::host::requests::tests::MockTransport;
use peri_acp_types::session::SESSION_INPUT_CLOSING_REASON;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn session_io_preparation_rejects_mutations_during_close_but_allows_snapshot() {
    let temporary = tempfile::TempDir::new().unwrap();
    let (_cfg, mut states, session_id) =
        crate::host::requests::tests::user_input_tests::make_user_input_session(&temporary).await;
    states.get_mut(&session_id).unwrap().closing = true;
    let params = json!({"sessionId": session_id});
    for method in [
        "session/input/enqueue",
        "session/input/dispatch",
        "session/input/takeback",
    ] {
        let error = crate::host::requests::session_io::prepare(method, &params, &states)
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
    assert!(
        crate::host::requests::session_io::prepare("session/input/snapshot", &params, &states)
            .is_ok()
    );
    // 非输入变更的关闭拒绝保持裸 -32010，不能误用输入关闭标记。
    let error = crate::host::requests::session_io::prepare("_peri/cron_activity", &params, &states)
        .err()
        .unwrap();
    assert_eq!(error.code, -32010);
    assert_eq!(error.data, None);
    let error = crate::host::requests::session_io::prepare(
        "session/input/enqueue",
        &json!({"sessionId": "missing"}),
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
