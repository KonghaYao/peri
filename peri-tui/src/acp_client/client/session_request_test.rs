use super::{AcpError, AcpTuiClient, Value, json};

use crate::acp_client::interaction_lifecycle::TransitionKind;
use crate::kit::atoms;
use peri_acp::transport::mpsc::MpscServerTransport;
use peri_acp::transport::types::IncomingMessage;
use peri_acp::transport::types::RequestId;
use serial_test::serial;
use std::sync::atomic::Ordering;
use std::time::Duration;

const WINDOW_SESSION: &str = "window-target";
const WINDOW_SENTINEL_SESSION: &str = "window-sentinel";
const WINDOW_SENTINEL_SEQ: u64 = 41;

/// 窗口开关与 consumer 状态是进程全局的：用例串行执行并在结束时恢复默认值。
struct WindowAtomsGuard;

impl Drop for WindowAtomsGuard {
    fn drop(&mut self) {
        atoms::HISTORY_WINDOW_V1.set(false);
        atoms::HISTORY_WINDOW_CAPABLE.set(false);
        crate::kit::history_page_consumer::reset_window_paging_state();
    }
}

/// 打开窗口路径并放一个哨兵：enqueue 会把状态重置成目标会话，未 enqueue 则保持哨兵。
fn enable_window_path() -> WindowAtomsGuard {
    atoms::HISTORY_WINDOW_V1.set(true);
    atoms::HISTORY_WINDOW_CAPABLE.set(true);
    crate::kit::history_page_consumer::reset_window_paging_state();
    {
        let handle = atoms::HISTORY_WINDOW_PAGING.state();
        let mut state = handle.write();
        state.session_id = WINDOW_SENTINEL_SESSION.to_owned();
        state.next_request_seq = WINDOW_SENTINEL_SEQ;
    }
    WindowAtomsGuard
}

fn window_state() -> (String, u64) {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let state = handle.read();
    (state.session_id.clone(), state.next_request_seq)
}

fn snapshot_payload() -> Value {
    json!({
        "sessionId": WINDOW_SESSION,
        "generation": "g",
        "revision": 1,
        "items": [],
    })
}

async fn next_request(server: &MpscServerTransport) -> (RequestId, String, Value) {
    let message = tokio::time::timeout(Duration::from_secs(5), server.recv())
        .await
        .expect("expected a client request")
        .expect("transport must stay open");
    match message {
        IncomingMessage::Request { id, method, params } => (id, method, params),
        other => panic!("expected request, got {other:?}"),
    }
}

/// 初始化成功之后才 enqueue `history.open`：快照请求发出时尚未入队，成功后才入队一次。
#[tokio::test]
#[serial]
async fn window_open_is_enqueued_only_after_session_initialization_succeeds() {
    let _guard = enable_window_path();
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.user_input_queue.store(true, Ordering::Release);
    let loader = client.clone();
    let load = tokio::spawn(async move { loader.load_session(WINDOW_SESSION, "/tmp", None).await });

    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    server.send_response(id, Ok(json!({}))).await.expect("window open is enqueued only after session initialization succeeds: fixture task and request must complete successfully");

    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/input/snapshot");
    assert_eq!(
        window_state(),
        (WINDOW_SENTINEL_SESSION.to_owned(), WINDOW_SENTINEL_SEQ),
        "用户输入快照完成前不得 enqueue 窗口 open"
    );
    server
        .send_response(id, Ok(snapshot_payload()))
        .await
        .expect("window open is enqueued only after session initialization succeeds: fixture task and request must complete successfully");

    assert_eq!(load.await.expect("window open is enqueued only after session initialization succeeds: the fixture operation must finish without an inner failure").expect("window open is enqueued only after session initialization succeeds: the fixture operation must finish without an inner failure"), WINDOW_SESSION);
    assert_eq!(
        window_state(),
        (WINDOW_SESSION.to_owned(), WINDOW_SENTINEL_SEQ + 1),
        "初始化成功后恰好 enqueue 一次 open（重置状态且请求序号跨会话边界继续单调）"
    );
    client.close();
}

/// 初始化失败不得 enqueue：哨兵状态保持不变（Headless 不触发 session boundary 重置）。
#[tokio::test]
#[serial]
async fn failed_session_initialization_does_not_enqueue_window_open() {
    let _guard = enable_window_path();
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.user_input_queue.store(true, Ordering::Release);
    let loader = client.clone();
    let load = tokio::spawn(async move { loader.load_session(WINDOW_SESSION, "/tmp", None).await });

    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    server.send_response(id, Ok(json!({}))).await.expect("failed session initialization does not enqueue window open: fixture task and request must complete successfully");

    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/input/snapshot");
    server
        .send_response(id, Err(AcpError::new(-32603, "snapshot failed")))
        .await
        .expect("failed session initialization does not enqueue window open: fixture task and request must complete successfully");

    // 初始化失败分支会关闭本会话；响应它，load 才能返回错误。
    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/close");
    server.send_response(id, Ok(json!({}))).await.expect("failed session initialization does not enqueue window open: fixture task and request must complete successfully");

    let error = load
        .await
        .expect("failed session initialization does not enqueue window open: fixture task and request must complete successfully")
        .expect_err("initialization failure must fail the load");
    assert_eq!(error.code, -32603);
    assert_eq!(
        window_state(),
        (WINDOW_SENTINEL_SESSION.to_owned(), WINDOW_SENTINEL_SEQ),
        "初始化失败不得 enqueue 窗口 open"
    );
    client.close();
}

/// 新建会话与恢复会话统一：初始化成功后恰好 enqueue 一次 `history.open`。
#[tokio::test]
#[serial]
async fn new_session_enqueues_window_open_after_initialization_succeeds() {
    let _guard = enable_window_path();
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.user_input_queue.store(true, Ordering::Release);
    let creator = client.clone();
    let create = tokio::spawn(async move { creator.new_session("/tmp", None).await });

    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/new");
    // Headless（`-p/--print`）不注入 TUI 专属指令：`_meta` 整体缺席。
    assert!(
        params.get("_meta").is_none(),
        "headless session/new 不得带 _meta"
    );
    server
        .send_response(id, Ok(json!({ "sessionId": WINDOW_SESSION })))
        .await
        .expect("new session enqueues window open after initialization succeeds: fixture task and request must complete successfully");

    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/input/snapshot");
    assert_eq!(
        window_state(),
        (WINDOW_SENTINEL_SESSION.to_owned(), WINDOW_SENTINEL_SEQ),
        "用户输入快照完成前不得 enqueue 窗口 open"
    );
    server
        .send_response(id, Ok(snapshot_payload()))
        .await
        .expect("new session enqueues window open after initialization succeeds: fixture task and request must complete successfully");

    assert_eq!(create.await.expect("new session enqueues window open after initialization succeeds: the fixture operation must finish without an inner failure").expect("new session enqueues window open after initialization succeeds: the fixture operation must finish without an inner failure"), WINDOW_SESSION);
    assert_eq!(
        window_state(),
        (WINDOW_SESSION.to_owned(), WINDOW_SENTINEL_SEQ + 1),
        "新建会话初始化成功后恰好 enqueue 一次 open（请求序号继续单调）"
    );
    client.close();
}

/// 新建会话初始化失败同样不得 enqueue，保持哨兵状态。
#[tokio::test]
#[serial]
async fn failed_new_session_does_not_enqueue_window_open() {
    let _guard = enable_window_path();
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.user_input_queue.store(true, Ordering::Release);
    let creator = client.clone();
    let create = tokio::spawn(async move { creator.new_session("/tmp", None).await });

    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/new");
    // Headless（`-p/--print`）不注入 TUI 专属指令：`_meta` 整体缺席。
    assert!(
        params.get("_meta").is_none(),
        "headless session/new 不得带 _meta"
    );
    server
        .send_response(id, Ok(json!({ "sessionId": WINDOW_SESSION })))
        .await
        .expect("failed new session does not enqueue window open: fixture task and request must complete successfully");

    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/input/snapshot");
    server
        .send_response(id, Err(AcpError::new(-32603, "snapshot failed")))
        .await
        .expect("failed new session does not enqueue window open: fixture task and request must complete successfully");

    let (id, method, _) = next_request(&server).await;
    assert_eq!(method, "session/close");
    server.send_response(id, Ok(json!({}))).await.expect("failed new session does not enqueue window open: fixture task and request must complete successfully");

    let error = create
        .await
        .expect("failed new session does not enqueue window open: fixture task and request must complete successfully")
        .expect_err("initialization failure must fail the new session");
    assert_eq!(error.code, -32603);
    assert_eq!(
        window_state(),
        (WINDOW_SENTINEL_SESSION.to_owned(), WINDOW_SENTINEL_SEQ),
        "新建会话初始化失败不得 enqueue 窗口 open"
    );
    client.close();
}

#[tokio::test]
async fn session_request_does_not_hold_operation_gate_while_waiting_for_wire_response() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let identity = client.stable_session_identity().expect("session request does not hold operation gate while waiting for wire response: the stable_session_identity fixture operation uses valid inputs");
    let requester = client.clone();
    let task = tokio::spawn(async move {
        requester
            .send_session_request(&identity, "cron/list", json!({"sessionId":"session-a"}))
            .await
    });
    let Some(IncomingMessage::Request { id, .. }) = server.recv().await else {
        panic!("request")
    };
    let gate = client.lifecycle.operation_gate();
    let operation = tokio::time::timeout(std::time::Duration::from_millis(100), gate.lock())
        .await
        .expect("network wait cannot own operation gate");
    drop(operation);
    server
        .send_response(id, Ok(json!({"jobs":[]})))
        .await
        .expect("session request does not hold operation gate while waiting for wire response: fixture task and request must complete successfully");
    task.await.expect("session request does not hold operation gate while waiting for wire response: fixture task and request must complete successfully").expect("session request does not hold operation gate while waiting for wire response: fixture task and request must complete successfully");
}

#[tokio::test]
async fn reloading_same_session_retires_previous_request_identity() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let old = client.stable_session_identity().expect("reloading same session retires previous request identity: the stable_session_identity fixture operation uses valid inputs");
    let transition = client
        .lifecycle
        .begin_transition(TransitionKind::Load, Some("session-a".into()))
        .expect("reloading same session retires previous request identity: the begin_transition fixture operation uses valid inputs");
    client
        .lifecycle
        .commit_stable(transition.generation, "session-a".into());
    assert_ne!(client.stable_session_identity().expect("reloading same session retires previous request identity: the stable_session_identity fixture operation uses valid inputs"), old);
    assert!(
        client
            .send_session_request(
                &old,
                "cron/remove",
                json!({"sessionId":"session-a","id":"job"})
            )
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), server.recv())
            .await
            .is_err()
    );
}

use peri_acp::transport::AcpTransport;

#[tokio::test]
#[serial]
async fn v1_load_emits_history_completion_after_replayed_notifications() {
    crate::kit::atoms::init_atoms();
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, mut notification_rx) = AcpTuiClient::new_interactive(transport);
    client.spawn_pump(notification_tx);
    let loader = client.clone();
    let load = tokio::spawn(async move { loader.load_session("existing", "/tmp", None).await });

    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    let generation = params
        .get("loadGeneration")
        .and_then(Value::as_str)
        .expect("V1 interactive load must carry loadGeneration")
        .to_owned();
    server
        .send_notification(
            "session/update",
            json!({
                "sessionId": "existing",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "old"},
                    "_meta": {"periReplay": true},
                },
            }),
        )
        .await
        .expect("replayed history notification must be delivered");
    server
        .send_notification(
            peri_acp_types::history_common::HISTORY_LOAD_COMPLETED_NOTIFICATION,
            json!({"sessionId": "existing", "loadGeneration": generation}),
        )
        .await
        .expect("host history completion must be delivered");
    server
        .send_response(id, Ok(json!({})))
        .await
        .expect("session/resume response must be delivered");
    assert_eq!(
        load.await
            .expect("load session task must not panic")
            .expect("load session must succeed"),
        "existing"
    );

    let first = tokio::time::timeout(Duration::from_secs(2), notification_rx.recv())
        .await
        .expect("replayed notification must reach the queue")
        .expect("notification channel must stay open");
    assert!(
        matches!(
            first,
            crate::acp_client::AcpNotification::SessionUpdate { ref session_id, .. }
                if session_id == "existing"
        ),
        "replayed history must precede completion: {first:?}"
    );
    let second = tokio::time::timeout(Duration::from_secs(2), notification_rx.recv())
        .await
        .expect("history completion must reach the queue")
        .expect("notification channel must stay open");
    match second {
        crate::acp_client::AcpNotification::HistoryLoadCompleted {
            session_id,
            load_generation,
        } => {
            assert_eq!(session_id, "existing");
            assert_eq!(load_generation, generation);
        }
        other => panic!("expected HistoryLoadCompleted after replay, got {other:?}"),
    }
    client.close();
}

#[tokio::test]
#[serial]
async fn v1_load_without_host_completion_does_not_synthesize_completion() {
    crate::kit::atoms::init_atoms();
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, mut notification_rx) = AcpTuiClient::new_interactive(transport);
    client.spawn_pump(notification_tx);
    let loader = client.clone();
    let load = tokio::spawn(async move { loader.load_session("no-marker", "/tmp", None).await });

    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    assert!(params.get("loadGeneration").is_some());
    server
        .send_notification(
            "session/update",
            json!({
                "sessionId": "no-marker",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "old"},
                    "_meta": {"periReplay": true},
                },
            }),
        )
        .await
        .expect("replayed history notification must be delivered");
    server
        .send_response(id, Ok(json!({})))
        .await
        .expect("session/resume response must be delivered");
    load.await
        .expect("load session task must not panic")
        .expect("load session must succeed");

    let first = tokio::time::timeout(Duration::from_secs(2), notification_rx.recv())
        .await
        .expect("replayed notification must reach the queue")
        .expect("notification channel must stay open");
    assert!(matches!(
        first,
        crate::acp_client::AcpNotification::SessionUpdate { .. }
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), notification_rx.recv())
            .await
            .is_err(),
        "missing host marker must not synthesize a local completion"
    );
    client.close();
}

/// 回放通知 + host 完成标记经 pump → notifier → bridge 时保持 FIFO：
/// 完成事件必须在最后一条回放之后才被桥接消费，且仅在完成到达后置 ready。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn v1_host_completion_trails_replayed_updates_through_delayed_forwarder() {
    for round in 0..4 {
        crate::kit::atoms::init_atoms();
        let session = format!("fifo-{round}");
        crate::kit::session_boundary::project_session_boundary(Some(&session));
        let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
        let (client, notification_tx, notification_rx) = AcpTuiClient::new_interactive(transport);
        client.spawn_pump(notification_tx);
        let loader = client.clone();
        let load_session = session.clone();
        let load =
            tokio::spawn(async move { loader.load_session(&load_session, "/tmp", None).await });

        let (id, method, params) = next_request(&server).await;
        assert_eq!(method, "session/resume");
        let generation = params
            .get("loadGeneration")
            .and_then(Value::as_str)
            .expect("interactive V1 load must carry loadGeneration")
            .to_owned();
        for index in 0..3 {
            server
                .send_notification(
                    "session/update",
                    json!({
                        "sessionId": session,
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": format!("old-{index}")},
                            "_meta": {"periReplay": true},
                        },
                    }),
                )
                .await
                .expect("replay notification must be delivered");
        }
        server
            .send_response(id, Ok(json!({})))
            .await
            .expect("session/resume response must be delivered");
        load.await
            .expect("load task must not panic")
            .expect("load must succeed");
        assert!(
            !crate::kit::atoms::SESSION_QUEST_MODE
                .state()
                .read()
                .history_ready,
            "completion must not run before forwarded notifications"
        );

        // 先把已排队的回放通知交给 notifier/bridge；完成标记要等回放断言后再发，
        // 否则桥接任务可能在测试断言前先处理完成事件，产生调度竞争。
        // 延迟启动 notifier/bridge：队列中已按回放顺序排好。
        let (bridge_tx, bridge_rx) =
            tokio::sync::mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
        let (observed_tx, mut observed_rx) = tokio::sync::mpsc::unbounded_channel();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let bridge = crate::kit::acp_bridge::spawn_acp_bridge_observed(
            bridge_rx,
            shutdown.clone(),
            observed_tx,
        );
        let notifier = crate::kit::acp_notifier::spawn_kit_notifier(
            notification_rx,
            crate::kit::acp_notifier::BridgeSink::direct(bridge_tx),
            shutdown.clone(),
        );

        for index in 0..3 {
            let observed = tokio::time::timeout(Duration::from_secs(5), observed_rx.recv())
                .await
                .unwrap_or_else(|_| panic!("round {round}: replay {index} must reach the bridge"))
                .expect("observed channel must stay open");
            assert!(observed, "round {round}: replay event must be accepted");
            assert!(
                !crate::kit::atoms::SESSION_QUEST_MODE
                    .state()
                    .read()
                    .history_ready,
                "round {round}: history must stay unready until completion event"
            );
        }
        server
            .send_notification(
                peri_acp_types::history_common::HISTORY_LOAD_COMPLETED_NOTIFICATION,
                json!({"sessionId": session, "loadGeneration": generation}),
            )
            .await
            .expect("host completion must be delivered");
        let observed = tokio::time::timeout(Duration::from_secs(5), observed_rx.recv())
            .await
            .unwrap_or_else(|_| panic!("round {round}: completion event must reach the bridge"))
            .expect("observed channel must stay open");
        assert!(observed, "round {round}: completion event must be accepted");
        assert!(
            crate::kit::atoms::SESSION_QUEST_MODE
                .state()
                .read()
                .history_ready,
            "round {round}: host completion must mark history ready"
        );

        shutdown.cancel();
        notifier.abort();
        bridge.abort();
        client.close();
    }
}
