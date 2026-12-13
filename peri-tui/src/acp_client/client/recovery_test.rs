use super::AcpTuiClient;

use peri_acp::transport::AcpTransport;
use peri_acp::transport::mpsc::MpscServerTransport;
use peri_acp::transport::types::AcpError;
use peri_acp::transport::types::IncomingMessage;
use peri_acp::transport::types::RequestId;
use serde_json::{Value, json};
use std::time::Duration;

const TARGET: &str = "target-thread";
const EFFECTIVE_CWD: &str = "/worktrees/feature/src";

/// 会话过渡（`project_session_boundary` / `project_execution_cwd`）会写多个全局
/// atom。测试必须整体保存并在结束（含 panic）时恢复，否则并行 lib 测试互相污染；
/// 只清 popup 两个 atom 不够。
struct UiAtomsGuard(Vec<Box<dyn FnOnce()>>);

impl UiAtomsGuard {
    fn capture() -> Self {
        use crate::kit::atoms;
        let mut restores: Vec<Box<dyn FnOnce()>> = Vec::new();
        macro_rules! save_atom {
            ($atom:expr) => {{
                let saved = $atom.state().read().clone();
                restores.push(Box::new(move || *$atom.state().write() = saved));
            }};
        }
        save_atom!(atoms::ACTIVE_SESSION_ID);
        save_atom!(atoms::ACTIVE_EXECUTION_CWD);
        save_atom!(atoms::SERVICE_SNAPSHOT);
        save_atom!(atoms::FILE_LIST);
        save_atom!(atoms::HOOK_LIST);
        save_atom!(atoms::PLUGIN_LIST);
        save_atom!(atoms::MCP_SERVERS);
        save_atom!(atoms::BRIDGE_RESET_COUNTER);
        save_atom!(atoms::VIEW_MODELS);
        save_atom!(atoms::ACP_STATE);
        save_atom!(atoms::INPUT_BUFFER);
        save_atom!(atoms::HITL_PENDING);
        save_atom!(atoms::ASK_USER_PENDING);
        save_atom!(atoms::OAUTH_INFO);
        save_atom!(atoms::OAUTH_SESSION_ID);
        save_atom!(atoms::OPEN_PANELS);
        save_atom!(atoms::ACTIVE_PANEL);
        save_atom!(atoms::POPUP_KIND);
        save_atom!(atoms::CONFIRM_PAYLOAD);
        save_atom!(atoms::REWIND_PREVIEW);
        save_atom!(atoms::REWIND_TARGET_TEXT);
        save_atom!(atoms::REWIND_PREVIEW_FINGERPRINT);
        save_atom!(atoms::REWIND_BUDGET_STATE);
        save_atom!(atoms::REWIND_QUERY_ERROR);
        save_atom!(atoms::TODO_ITEMS);
        save_atom!(atoms::GOAL_SNAPSHOT);
        save_atom!(atoms::INPUT_HISTORY_CURSOR);
        save_atom!(atoms::FOCUSED_ENTRY);
        save_atom!(atoms::FOLD_OVERRIDES);
        save_atom!(crate::kit::steer_state::STEERS);
        Self(restores)
    }
}

/// 通知没有 `Clone`：按消息文本保存/恢复，避免全局 atom 在并行测试间泄漏。
struct NotificationGuard(Option<String>);

impl NotificationGuard {
    fn capture() -> Self {
        let state = atoms::NOTIFICATION.state();
        let notice = state.read();
        Self(notice.as_ref().map(|notice| notice.message.clone()))
    }
}

impl Drop for NotificationGuard {
    fn drop(&mut self) {
        atoms::NOTIFICATION.set(self.0.take().map(|message| atoms::Notification {
            message,
            until: peri_time::monotonic_now() + Duration::from_secs(1),
        }));
    }
}

impl Drop for UiAtomsGuard {
    fn drop(&mut self) {
        for restore in self.0.drain(..) {
            restore();
        }
    }
}

fn interactive_client() -> (AcpTuiClient, MpscServerTransport) {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new_interactive(transport);
    client
        .session_workspace
        .store(true, std::sync::atomic::Ordering::Release);
    (client, server)
}

fn context(cwd: &str) -> Value {
    json!({"version":1,"workspace":{
        "project_id":"00000000-0000-0000-0000-000000000001",
        "workspace_id":"00000000-0000-0000-0000-000000000002",
        "cwd":cwd,"root":"/worktrees/feature","relative_cwd":"src"
    },"binding":{
        "schema_version":1,"revision":1,
        "project_id":"00000000-0000-0000-0000-000000000001",
        "workspace_id":"00000000-0000-0000-0000-000000000002",
        "cwd_relative_to_workspace":"src"
    }})
}

async fn next_request(server: &MpscServerTransport) -> (RequestId, String, Value) {
    let msg = tokio::time::timeout(Duration::from_secs(5), server.recv())
        .await
        .expect("expected a client request")
        .expect("next request: fixture task and request must complete successfully");
    let IncomingMessage::Request { id, method, params } = msg else {
        panic!("expected request")
    };
    (id, method, params)
}

/// 断言在给定窗口内客户端没有发出任何新请求。
async fn assert_no_request(server: &MpscServerTransport, window: Duration) {
    match tokio::time::timeout(window, server.recv()).await {
        Err(_) => {}
        Ok(message) => {
            panic!("unexpected client request after session load: {message:?}")
        }
    }
}

/// 等客户端请求；若请求方任务先结束（成功或失败），把真实结果暴露出来——
/// 只等 wire 会把它报成 5 秒超时，看不出客户端为什么没发请求。
async fn next_request_or_task(
    server: &MpscServerTransport,
    task: &mut tokio::task::JoinHandle<Result<String, AcpError>>,
) -> (RequestId, String, Value) {
    loop {
        tokio::select! {
            result = &mut *task => panic!("客户端未发出请求就结束: {result:?}"),
            message = server.recv() => {
                let Some(IncomingMessage::Request { id, method, params }) = message else {
                    continue;
                };
                return (id, method, params);
            }
        }
    }
}

/// 协商到 `session/resume` 请求按其结果回答为止，返回 load 的请求参数。
async fn reach_load(server: &MpscServerTransport, response: Result<Value, AcpError>) -> Value {
    let (id, method, params) = next_request(server).await;
    assert_eq!(method, "peri/session_context");
    assert_eq!(params["sessionId"], TARGET);
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("reach load: fixture task and request must complete successfully");
    let (id, method, params) = next_request(server).await;
    assert_eq!(method, "session/resume");
    assert_eq!(params["replayFrom"], json!({"type":"start"}));
    server
        .send_response(id, response)
        .await
        .expect("reach load: fixture task and request must complete successfully");
    params
}

#[tokio::test]
#[serial_test::serial]
async fn load_by_id_has_no_recovery_popup_or_reset_request() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    let (load, params) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            client.load_session(TARGET, "/another-machine", None),
            reach_load(&server, Ok(json!({})))
        )
    })
    .await
    .expect("session load must complete without a recovery decision");
    assert_eq!(params["sessionId"], TARGET);
    assert_eq!(params["cwd"], EFFECTIVE_CWD);
    assert_eq!(load.expect("load by id has no recovery popup or reset request: the fixture establishes load before this assertion"), TARGET);
    assert_eq!(
        client.current_execution_cwd().as_deref(),
        Some(EFFECTIVE_CWD)
    );
    assert!(CONFIRM_PAYLOAD.state().read().is_none());
    assert_no_request(&server, Duration::from_millis(50)).await;
}

#[tokio::test]
#[serial_test::serial]
async fn load_ignores_legacy_execution_admission_metadata() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    let (load, params) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            client.load_session(TARGET, "/startup", None),
            reach_load(
                &server,
                Ok(json!({"_meta": {"peri.sessionWorkspaceV1": {
                    "read_only": {"reason": "execution_busy"},
                    "restore_warning": "former_owner_unverified"
                }}}))
            )
        )
    })
    .await
    .expect("legacy metadata must not affect session loading");
    assert_eq!(load.expect("load ignores legacy execution admission metadata: the fixture establishes load before this assertion"), TARGET);
    assert_eq!(params["cwd"], EFFECTIVE_CWD);
    assert!(client.check_restore_error().is_ok());
    assert_eq!(atoms::ACTIVE_SESSION_ID.state().read().as_str(), TARGET);
    assert!(CONFIRM_PAYLOAD.state().read().is_none());
    assert_no_request(&server, Duration::from_millis(50)).await;
}

/// `/clear` 先关闭旧会话：`-32010` 是 ACP 明示的可重试错误，客户端必须在预算内
/// 重放同一 `session/close`，而不是把 incomplete 当成切换失败。
#[tokio::test]
#[serial_test::serial]
async fn close_incomplete_is_replayed_before_establishing_next_session() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    let opener = client.clone();
    let first = tokio::spawn(async move { opener.new_session("/w", None).await });
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/new");
    assert_eq!(params["cwd"], "/w");
    // 交互式 TUI 在 `session/new` 冻结专属指令。
    assert_eq!(
        params["_meta"]["peri.instructions"],
        crate::acp_client::TUI_SESSION_INSTRUCTIONS
    );
    server
        .send_response(id, Ok(json!({ "sessionId": "first" })))
        .await
        .expect("close incomplete is replayed before establishing next session: fixture task and request must complete successfully");
    assert_eq!(first.await.expect("close incomplete is replayed before establishing next session: the fixture operation must finish without an inner failure").expect("close incomplete is replayed before establishing next session: the fixture operation must finish without an inner failure"), "first");

    let reopener = client.clone();
    let second = tokio::spawn(async move { reopener.new_session("/w", None).await });
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/close");
    assert_eq!(params["sessionId"], "first");
    server
        .send_response(id, Err(AcpError::new(-32010, "Session close incomplete")))
        .await
        .expect("close incomplete is replayed before establishing next session: fixture task and request must complete successfully");
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/close");
    assert_eq!(
        params["sessionId"], "first",
        "incomplete 必须重放同一关闭请求"
    );
    server.send_response(id, Ok(json!({}))).await.expect("close incomplete is replayed before establishing next session: fixture task and request must complete successfully");
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/new");
    assert_eq!(params["cwd"], "/w");
    server
        .send_response(id, Ok(json!({ "sessionId": "second" })))
        .await
        .expect("close incomplete is replayed before establishing next session: fixture task and request must complete successfully");
    assert_eq!(second.await.expect("close incomplete is replayed before establishing next session: the fixture operation must finish without an inner failure").expect("close incomplete is replayed before establishing next session: the fixture operation must finish without an inner failure"), "second");
    assert!(client.check_restore_error().is_ok());
    assert_eq!(client.current_session_id().as_deref(), Some("second"));
}

/// 冷 load 清理未完成：服务端把连接绑定到 owner；客户端必须记住它，下一次切换先
/// close(owner)，否则会被 `session_switch_requires_close` 永久拒绝。
#[tokio::test]
#[serial_test::serial]
async fn cleanup_incomplete_load_remembers_owner_for_next_switch() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    let cleanup = AcpError::new(-32010, "Session cleanup incomplete").with_data(json!({
        "reason": "session_cleanup_incomplete",
        "sessionId": TARGET,
    }));
    let (load, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            client.load_session(TARGET, "/startup", None),
            reach_load(&server, Err(cleanup))
        )
    })
    .await
    .expect("cleanup-incomplete load must return");
    assert_eq!(load.expect_err("cleanup incomplete load remembers owner for next switch: the invalid fixture must be rejected").code, -32010);

    let switcher = client.clone();
    let next = tokio::spawn(async move { switcher.new_session("/w", None).await });
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/close");
    assert_eq!(params["sessionId"], TARGET, "必须先关闭 cleanup owner");
    server.send_response(id, Ok(json!({}))).await.expect("cleanup incomplete load remembers owner for next switch: fixture task and request must complete successfully");
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/new");
    server
        .send_response(id, Ok(json!({ "sessionId": "after-cleanup" })))
        .await
        .expect("cleanup incomplete load remembers owner for next switch: fixture task and request must complete successfully");
    assert_eq!(next.await.expect("cleanup incomplete load remembers owner for next switch: the fixture operation must finish without an inner failure").expect("cleanup incomplete load remembers owner for next switch: the fixture operation must finish without an inner failure"), "after-cleanup");
    assert!(client.check_restore_error().is_ok());
}

/// 同一 ID 重试也必须先关闭 cleanup owner，再重新 cold load；否则服务端仍绑定
/// 在 closing 会话上，重载会再次被 `session_switch_requires_close` 拒绝。
#[tokio::test]
#[serial_test::serial]
async fn cleanup_incomplete_same_id_retry_closes_owner_first() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    let cleanup = AcpError::new(-32010, "Session cleanup incomplete").with_data(json!({
        "reason": "session_cleanup_incomplete",
        "sessionId": TARGET,
    }));
    let (load, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            client.load_session(TARGET, "/startup", None),
            reach_load(&server, Err(cleanup))
        )
    })
    .await
    .expect("cleanup-incomplete load must return");
    assert_eq!(load.expect_err("cleanup incomplete same id retry closes owner first: the invalid fixture must be rejected").code, -32010);

    let retry = client.clone();
    let next = tokio::spawn(async move { retry.load_session(TARGET, "/startup", None).await });
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "peri/session_context");
    assert_eq!(params["sessionId"], TARGET);
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("cleanup incomplete same id retry closes owner first: fixture task and request must complete successfully");
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/close");
    assert_eq!(params["sessionId"], TARGET, "同 ID 重试也必须先关闭 owner");
    server.send_response(id, Ok(json!({}))).await.expect("cleanup incomplete same id retry closes owner first: fixture task and request must complete successfully");
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    assert_eq!(params["sessionId"], TARGET);
    server.send_response(id, Ok(json!({}))).await.expect("cleanup incomplete same id retry closes owner first: fixture task and request must complete successfully");
    assert_eq!(next.await.expect("cleanup incomplete same id retry closes owner first: the fixture operation must finish without an inner failure").expect("cleanup incomplete same id retry closes owner first: the fixture operation must finish without an inner failure"), TARGET);
}

/// 关闭旧会话持续 incomplete：失败后必须保留旧身份，下一次建立会话先重放同一
/// 关闭——不得绕过关闭直接 `session/new`（服务端旧会话可能仍在 Closing），也不得
/// 写入粘滞 `restore_error`（那会让后续每次发送/建立都被同一条陈旧错误拦截）。
#[tokio::test]
#[serial_test::serial]
async fn incomplete_close_failure_keeps_old_session_pending() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    let opener = client.clone();
    let first = tokio::spawn(async move { opener.new_session("/w", None).await });
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/new");
    server
        .send_response(id, Ok(json!({ "sessionId": "first" })))
        .await
        .expect("incomplete close failure keeps old session pending: fixture task and request must complete successfully");
    assert_eq!(first.await.expect("incomplete close failure keeps old session pending: the fixture operation must finish without an inner failure").expect("incomplete close failure keeps old session pending: the fixture operation must finish without an inner failure"), "first");

    let reopener = client.clone();
    let mut attempt = tokio::spawn(async move { reopener.new_session("/w", None).await });
    let mut replays = 0usize;
    let error = loop {
        tokio::select! {
            result = &mut attempt => break result.expect("incomplete close failure keeps old session pending: the fixture establishes result before this assertion").expect_err("incomplete close failure keeps old session pending: the invalid fixture must be rejected"),
            message = server.recv() => {
                let Some(IncomingMessage::Request { id, method, params }) = message else {
                    panic!("关闭预算内客户端只应重放 session/close");
                };
                assert_eq!(method, "session/close");
                assert_eq!(params["sessionId"], "first");
                replays += 1;
                server
                    .send_response(id, Err(AcpError::new(-32010, "Session close incomplete")))
                    .await
                    .expect("incomplete close failure keeps old session pending: the fixture operation must finish without an inner failure");
            }
        }
    };
    assert_eq!(error.code, -32010);
    assert!(
        replays > 1,
        "incomplete 必须在预算内重放：replays={replays}"
    );
    assert!(
        client.check_restore_error().is_ok(),
        "关闭失败不得写入粘滞错误"
    );
    assert!(!client.has_session(), "关闭失败后本会话身份不再保留");

    let retry_client = client.clone();
    let retry = tokio::spawn(async move { retry_client.new_session("/w", None).await });
    let (id, method, params) = next_request(&server).await;
    assert_eq!(
        method, "session/close",
        "重试必须先完成同一个关闭，而不是绕过它新建会话"
    );
    assert_eq!(params["sessionId"], "first");
    server.send_response(id, Ok(json!({}))).await.expect("incomplete close failure keeps old session pending: fixture task and request must complete successfully");
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/new");
    assert_eq!(params["cwd"], "/w");
    server
        .send_response(id, Ok(json!({ "sessionId": "second" })))
        .await
        .expect("incomplete close failure keeps old session pending: fixture task and request must complete successfully");
    assert_eq!(retry.await.expect("incomplete close failure keeps old session pending: the fixture operation must finish without an inner failure").expect("incomplete close failure keeps old session pending: the fixture operation must finish without an inner failure"), "second");
    assert!(client.check_restore_error().is_ok());
}

/// 关闭 A 失败打断「加载 B」：下一次输入必须继续关闭 A 并完成加载 B，不得改去
/// 新建空会话——那会静默丢掉用户要的历史上下文。
#[tokio::test]
#[serial_test::serial]
async fn incomplete_close_keeps_pending_load_target() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    let opener = client.clone();
    let first = tokio::spawn(async move { opener.new_session("/w", None).await });
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/new");
    server
        .send_response(id, Ok(json!({ "sessionId": "first" })))
        .await
        .expect("incomplete close keeps pending load target: fixture task and request must complete successfully");
    assert_eq!(first.await.expect("incomplete close keeps pending load target: the fixture operation must finish without an inner failure").expect("incomplete close keeps pending load target: the fixture operation must finish without an inner failure"), "first");

    let switcher = client.clone();
    let mut attempt = tokio::spawn(async move { switcher.load_session(TARGET, "/w", None).await });
    let (id, method, params) = next_request_or_task(&server, &mut attempt).await;
    assert_eq!(method, "peri/session_context");
    assert_eq!(params["sessionId"], TARGET);
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("incomplete close keeps pending load target: fixture task and request must complete successfully");

    let error = loop {
        tokio::select! {
            result = &mut attempt => break result.expect("incomplete close keeps pending load target: the fixture establishes result before this assertion").expect_err("incomplete close keeps pending load target: the invalid fixture must be rejected"),
            message = server.recv() => {
                let Some(IncomingMessage::Request { id, method, params }) = message else {
                    panic!("关闭预算内客户端只应重放 session/close");
                };
                assert_eq!(method, "session/close");
                assert_eq!(params["sessionId"], "first");
                server
                    .send_response(id, Err(AcpError::new(-32010, "Session close incomplete")))
                    .await
                    .expect("incomplete close keeps pending load target: the fixture operation must finish without an inner failure");
            }
        }
    };
    assert_eq!(error.code, -32010);
    assert!(!client.has_session(), "关闭失败后本会话身份不再保留");

    // 下一次输入：先关闭同一个「first」，然后完成被打断的加载。
    let sender = client.clone();
    let mut resumed = tokio::spawn(async move { sender.ensure_session("/w", None).await });
    let (id, method, params) = next_request_or_task(&server, &mut resumed).await;
    assert_eq!(method, "peri/session_context");
    assert_eq!(params["sessionId"], TARGET);
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("incomplete close keeps pending load target: fixture task and request must complete successfully");
    let (id, method, params) = next_request_or_task(&server, &mut resumed).await;
    assert_eq!(method, "session/close", "重试必须先完成同一个关闭");
    assert_eq!(params["sessionId"], "first");
    server.send_response(id, Ok(json!({}))).await.expect("incomplete close keeps pending load target: fixture task and request must complete successfully");
    let (id, method, params) = next_request_or_task(&server, &mut resumed).await;
    assert_eq!(
        method, "session/resume",
        "必须完成被打断的加载，而不是新建空会话"
    );
    assert_eq!(params["sessionId"], TARGET);
    server.send_response(id, Ok(json!({}))).await.expect("incomplete close keeps pending load target: fixture task and request must complete successfully");
    assert_eq!(resumed.await.expect("incomplete close keeps pending load target: the fixture operation must finish without an inner failure").expect("incomplete close keeps pending load target: the fixture operation must finish without an inner failure"), TARGET);
    assert_eq!(client.current_session_id().as_deref(), Some(TARGET));
    assert!(client.check_restore_error().is_ok());
}

/// load Ok + recovery failed meta：会话与历史保留，错误只作为可见注记。
#[tokio::test]
#[serial_test::serial]
async fn failed_recovery_meta_keeps_session_and_sets_notification() {
    let _guard = UiAtomsGuard::capture();
    let _notification = NotificationGuard::capture();
    let (client, server) = interactive_client();
    let (load, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            client.load_session(TARGET, "/startup", None),
            reach_load(
                &server,
                Ok(json!({"_meta": {"peri.recovery": {
                    "status": "failed",
                    "rootThreadId": TARGET,
                    "enteredThreadId": TARGET,
                    "recovered": [],
                    "reused": [],
                    "skipped": [],
                    "failures": [],
                    "error": {
                        "threadId": TARGET,
                        "kind": "corrupt",
                        "detail": "missing parent",
                        "executionBlocked": true
                    },
                    "executionBlocked": true
                }}}))
            )
        )
    })
    .await
    .expect("load 必须在部分成功契约下完成");
    assert_eq!(load.expect("failed recovery meta keeps session and sets notification: the fixture establishes load before this assertion"), TARGET);
    assert_eq!(
        atoms::ACTIVE_SESSION_ID.state().read().as_str(),
        TARGET,
        "恢复失败不得清空目标会话"
    );
    assert!(
        client.check_restore_error().is_ok(),
        "恢复失败不得写粘滞 restore_error"
    );
    let notification_state = atoms::NOTIFICATION.state();
    let notice_guard = notification_state.read();
    let notice = notice_guard.as_ref().expect("恢复失败必须有用户可见注记");
    assert!(notice.message.contains("corrupt"), "{}", notice.message);
    assert!(
        notice.message.contains("missing parent"),
        "{}",
        notice.message
    );
    drop(notice_guard);
    assert!(CONFIRM_PAYLOAD.state().read().is_none());
    assert_no_request(&server, Duration::from_millis(50)).await;
}

/// partial：历史加载成功，提示相关会话数量，不覆盖会话身份。
#[tokio::test]
#[serial_test::serial]
async fn partial_recovery_meta_sets_notification() {
    let _guard = UiAtomsGuard::capture();
    let _notification = NotificationGuard::capture();
    let (client, server) = interactive_client();
    let (load, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            client.load_session(TARGET, "/startup", None),
            reach_load(
                &server,
                Ok(json!({"_meta": {"peri.recovery": {
                    "status": "partial",
                    "rootThreadId": TARGET,
                    "enteredThreadId": TARGET,
                    "recovered": [TARGET],
                    "reused": [],
                    "skipped": [],
                    "failures": [{
                        "threadId": "broken-child",
                        "kind": "unavailable",
                        "detail": "store down",
                        "executionBlocked": false
                    }],
                    "executionBlocked": false
                }}}))
            )
        )
    })
    .await
    .expect("partial load 必须成功");
    assert_eq!(load.expect("partial recovery meta sets notification: the fixture establishes load before this assertion"), TARGET);
    assert_eq!(atoms::ACTIVE_SESSION_ID.state().read().as_str(), TARGET);
    let notification_state = atoms::NOTIFICATION.state();
    let notice = notification_state.read();
    let notice = notice
        .as_ref()
        .expect("partial recovery meta sets notification: fixture must have the expected variant");
    assert!(notice.message.contains('1'), "{}", notice.message);
    assert!(client.check_restore_error().is_ok());
}

/// 无法解析的 recovery meta 只告警，不影响 load。
#[tokio::test]
#[serial_test::serial]
async fn malformed_recovery_meta_is_ignored() {
    let _guard = UiAtomsGuard::capture();
    let _notification = NotificationGuard::capture();
    let (client, server) = interactive_client();
    let (load, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            client.load_session(TARGET, "/startup", None),
            reach_load(
                &server,
                Ok(json!({"_meta": {"peri.recovery": {"status": "unknown-shape"}}}))
            )
        )
    })
    .await
    .expect("损坏的恢复字段不得阻断 load");
    assert_eq!(
        load.expect(
            "malformed recovery meta is ignored: the fixture establishes load before this assertion"
        ),
        TARGET
    );
    assert!(client.check_restore_error().is_ok());
    assert_eq!(atoms::ACTIVE_SESSION_ID.state().read().as_str(), TARGET);
    assert!(atoms::NOTIFICATION.state().read().is_none());
}

/// 启动恢复失败后，下一次 ensure 先重试同一目标，而不是 session/new。
#[tokio::test]
#[serial_test::serial]
async fn startup_load_failure_is_retried_by_next_ensure() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    client.reserve_startup_restore().await;
    let loader = client.clone();
    let load =
        tokio::spawn(async move { loader.load_startup_session(TARGET, "/startup", None).await });

    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "peri/session_context");
    assert_eq!(params["sessionId"], TARGET);
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("startup load failure is retried by next ensure: fixture task and request must complete successfully");
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    server
        .send_response(id, Err(AcpError::new(-32603, "load failed")))
        .await
        .expect("startup load failure is retried by next ensure: fixture task and request must complete successfully");
    assert_eq!(load.await.expect("startup load failure is retried by next ensure: the fixture operation must finish without an inner failure").expect_err("startup load failure is retried by next ensure: the invalid fixture must be rejected").code, -32603);
    assert_eq!(
        client.startup_retry_target().as_deref(),
        Some(TARGET),
        "失败目标必须保留给下一次 ensure"
    );

    let retry_client = client.clone();
    let retry = tokio::spawn(async move { retry_client.ensure_session("/startup", None).await });
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "peri/session_context", "重试必须先解析同一目标");
    assert_eq!(params["sessionId"], TARGET);
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("startup load failure is retried by next ensure: fixture task and request must complete successfully");
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/resume", "重试不得变成 session/new");
    assert_eq!(params["sessionId"], TARGET);
    server.send_response(id, Ok(json!({}))).await.expect("startup load failure is retried by next ensure: fixture task and request must complete successfully");
    assert_eq!(retry.await.expect("startup load failure is retried by next ensure: the fixture operation must finish without an inner failure").expect("startup load failure is retried by next ensure: the fixture operation must finish without an inner failure"), TARGET);
    assert_eq!(client.startup_retry_target(), None);
    assert!(client.check_restore_error().is_ok());
    assert_eq!(atoms::ACTIVE_SESSION_ID.state().read().as_str(), TARGET);
}

/// 重试再次失败：返回真实错误，不静默新建会话。
#[tokio::test]
#[serial_test::serial]
async fn startup_load_failure_retry_does_not_create_a_new_session() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    client.reserve_startup_restore().await;
    let loader = client.clone();
    let load =
        tokio::spawn(async move { loader.load_startup_session(TARGET, "/startup", None).await });
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "peri/session_context");
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("startup load failure retry does not create a new session: fixture task and request must complete successfully");
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    server
        .send_response(id, Err(AcpError::new(-32603, "load failed")))
        .await
        .expect("startup load failure retry does not create a new session: fixture task and request must complete successfully");
    assert_eq!(load.await.expect("startup load failure retry does not create a new session: the fixture operation must finish without an inner failure").expect_err("startup load failure retry does not create a new session: the invalid fixture must be rejected").code, -32603);

    let retry_client = client.clone();
    let retry = tokio::spawn(async move { retry_client.ensure_session("/startup", None).await });
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "peri/session_context");
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("startup load failure retry does not create a new session: fixture task and request must complete successfully");
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    server
        .send_response(id, Err(AcpError::new(-32603, "still failing")))
        .await
        .expect("startup load failure retry does not create a new session: fixture task and request must complete successfully");
    assert_eq!(retry.await.expect("startup load failure retry does not create a new session: the fixture operation must finish without an inner failure").expect_err("startup load failure retry does not create a new session: the invalid fixture must be rejected").code, -32603);
    assert_eq!(client.startup_retry_target().as_deref(), Some(TARGET));
    assert_no_request(&server, Duration::from_millis(100)).await;
}

/// `/clear` 是显式新会话：清除失败目标与粘滞错误，下一次 ensure 不再重试。
#[tokio::test]
#[serial_test::serial]
async fn clear_after_startup_failure_creates_new_session() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    client.reserve_startup_restore().await;
    let loader = client.clone();
    let load =
        tokio::spawn(async move { loader.load_startup_session(TARGET, "/startup", None).await });
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "peri/session_context");
    server
        .send_response(id, Ok(context(EFFECTIVE_CWD)))
        .await
        .expect("clear after startup failure creates new session: fixture task and request must complete successfully");
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    server
        .send_response(id, Err(AcpError::new(-32603, "load failed")))
        .await
        .expect("clear after startup failure creates new session: fixture task and request must complete successfully");
    assert_eq!(load.await.expect("clear after startup failure creates new session: the fixture operation must finish without an inner failure").expect_err("clear after startup failure creates new session: the invalid fixture must be rejected").code, -32603);

    let clearer = client.clone();
    let clear = tokio::spawn(async move { clearer.new_session("/w", None).await });
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/new");
    assert_eq!(params["cwd"], "/w");
    server
        .send_response(id, Ok(json!({ "sessionId": "fresh" })))
        .await
        .expect("clear after startup failure creates new session: fixture task and request must complete successfully");
    assert_eq!(clear.await.expect("clear after startup failure creates new session: the fixture operation must finish without an inner failure").expect("clear after startup failure creates new session: the fixture operation must finish without an inner failure"), "fresh");
    assert_eq!(client.startup_retry_target(), None);
    assert!(client.check_restore_error().is_ok());
    let ensured = client.ensure_session("/w", None).await.expect("clear after startup failure creates new session: fixture task and request must complete successfully");
    assert_eq!(ensured, "fresh");
}

/// 历史目标预检失败时，用户仍能在原会话继续输入。
#[tokio::test]
#[serial_test::serial]
async fn failed_history_preflight_keeps_current_session_usable() {
    let _guard = UiAtomsGuard::capture();
    let (client, server) = interactive_client();
    let opener = client.clone();
    let first = tokio::spawn(async move { opener.new_session("/current", None).await });
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/new");
    server
        .send_response(id, Ok(json!({"sessionId": "current"})))
        .await
        .unwrap();
    assert_eq!(first.await.unwrap().unwrap(), "current");
    let before = client.stable_session_identity();
    let switcher = client.clone();
    let load = tokio::spawn(async move {
        switcher
            .load_session("deleted-target", "/current", None)
            .await
    });
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "peri/session_context");
    server
        .send_response(id, Err(AcpError::new(-32602, "session not found")))
        .await
        .unwrap();
    assert_eq!(
        load.await.unwrap().unwrap_err().message,
        "session not found"
    );
    assert_eq!(client.stable_session_identity(), before);
    assert_eq!(client.current_execution_cwd().as_deref(), Some("/current"));
    assert_eq!(atoms::ACTIVE_SESSION_ID.state().read().as_str(), "current");
    assert_eq!(
        client.ensure_session("/current", None).await.unwrap(),
        "current"
    );
    assert_no_request(&server, Duration::from_millis(100)).await;
    client.close();
}
use crate::kit::atoms::CONFIRM_PAYLOAD;

use crate::kit::atoms;
