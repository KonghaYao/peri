//! 用户队列的控制请求、执行准入与 MPSC/stdio 契约。

use crate::host::requests::tests::MockTransport;
use crate::host::AcpServerConfig;
use crate::host::SessionState;
use crate::provider::LlmProvider;

#[cfg(test)]
use peri_acp_types::PeriCaps;
use serde_json::json;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

#[path = "session_io_test.rs"]
mod session_io_tests;

#[path = "user_input_lag_test.rs"]
mod lag_tests;

async fn make_user_input_session(
    tmp: &tempfile::TempDir,
) -> (AcpServerConfig, HashMap<String, SessionState>, String) {
    let config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config(
            "a",
            "openai",
            "unused-test-key",
            "gpt-4o",
        ),
    );
    let provider = LlmProvider::from_config(&config).unwrap();
    let cfg = crate::host::requests::tests::make_server_config(config, provider, tmp).await;
    let mut sessions = HashMap::new();
    let sid = crate::host::requests::tests::register_session_with_history(
        &mut sessions,
        tmp.path().to_str().unwrap(),
        &cfg,
    )
    .await;
    cfg.session_manager
        .ensure_session(&sid, tmp.path().to_str().unwrap());
    cfg.session_manager.ensure_session_caps(&sid);
    (cfg, sessions, sid)
}

fn queue_initialize_params() -> Value {
    json!({
        "protocolVersion": 2,
        "info": {"name": "queue-tests", "version": "1"},
        "capabilities": {"_meta": {"peri.extensions": true, "peri.eventSchema":2,"peri.userInputQueue": true}}
    })
}

fn make_user_input_request(sid: &str, generation: &str, input_id: &str, text: &str) -> Value {
    json!({
        "sessionId": sid,
        "generation": generation,
        "commandId": format!("enqueue-{input_id}"),
        "inputId": input_id,
        "content": text,
        "originalDraft": text,
    })
}

#[tokio::test]
async fn test_user_input_methods_require_capability() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, mut sessions, sid) = make_user_input_session(&tmp).await;
    cfg.session_manager
        .caps_registry()
        .insert(sid.clone(), PeriCaps::default());
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    for method in [
        "session/input/enqueue",
        "session/input/dispatch",
        "session/input/takeback",
        "session/input/snapshot",
    ] {
        let error = crate::host::requests::handle_request(
            method,
            &json!({"sessionId": sid}),
            &cfg,
            &mut sessions,
            &transport,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, -32601, "未协商能力时所有队列 RPC 都应拒绝");
    }
    assert!(
        cfg.session_manager.user_input_mailbox_for(&sid).is_none(),
        "拒绝前不能建立队列 owner"
    );
}

#[tokio::test]
async fn test_user_input_takeback_and_dispatch_share_server_state() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, mut sessions, sid) = make_user_input_session(&tmp).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let initial = crate::host::requests::handle_request(
        "session/input/snapshot",
        &json!({"sessionId": sid}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let generation = initial["generation"].as_str().unwrap();
    let mailbox = cfg.session_manager.user_input_mailbox_for(&sid).unwrap();
    mailbox
        .attach_external_attempt(tokio_util::sync::CancellationToken::new(), false)
        .await
        .unwrap();
    let first_id = "00000000-0000-0000-0000-000000000001";
    let second_id = "00000000-0000-0000-0000-000000000002";
    for (id, text) in [(first_id, "第一行\n第二行"), (second_id, "稍后处理")] {
        crate::host::requests::handle_request(
            "session/input/enqueue",
            &make_user_input_request(&sid, generation, id, text),
            &cfg,
            &mut sessions,
            &transport,
        )
        .await
        .unwrap();
    }
    let sent = crate::host::requests::handle_request(
        "session/input/dispatch",
        &json!({
            "sessionId": sid,
            "generation": generation,
            "commandId": "send-second",
            "inputIds": [second_id],
        }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let taken = crate::host::requests::handle_request(
        "session/input/takeback",
        &json!({
            "sessionId": sid,
            "generation": generation,
            "commandId": "take-first",
            "inputId": first_id,
        }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(sent["results"][0]["state"], "dispatching", "只发布所选条目");
    assert_eq!(
        taken["takenBack"]["originalDraft"], "第一行\n第二行",
        "取回必须保留完整多行草稿"
    );
    assert_eq!(
        taken["snapshot"]["items"].as_array().unwrap().len(),
        1,
        "剩余队列只有已发布的第二条"
    );
    // thread_mq 中待发输入入队即写 MQ，「未交付」由发送选择约束；
    // 取回只需保证被撤回的行不残留。
    let withdrawn = peri_acp_types::messages::MessageId::from(
        uuid::Uuid::parse_str(first_id).expect("first input id is a uuid"),
    );
    let remaining = cfg
        .session_manager
        .v2_queue_for(&sid)
        .unwrap()
        .query(peri_acp_types::session::MqFilter::default())
        .await
        .expect("test MQ query");
    assert!(
        remaining.iter().all(|row| row.id != withdrawn),
        "取回后不能把被撤回的输入留在 MQ"
    );
}

#[tokio::test]
async fn test_user_input_generation_invalidation_rejects_old_command() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, mut sessions, sid) = make_user_input_session(&tmp).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let old = crate::host::requests::handle_request(
        "session/input/snapshot",
        &json!({"sessionId": sid}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    cfg.session_manager.invalidate_user_input_mailbox(&sid);
    let request = make_user_input_request(
        &sid,
        old["generation"].as_str().unwrap(),
        "00000000-0000-0000-0000-000000000001",
        "旧请求",
    );
    let error = crate::host::requests::handle_request(
        "session/input/enqueue",
        &request,
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap_err();
    let data = error.data.unwrap();
    assert_eq!(error.code, -32602, "旧 generation 必须明确拒绝");
    assert_eq!(data["rejected"], true, "拒绝标记让客户端保留草稿");
    assert_ne!(
        data["snapshot"]["generation"], old["generation"],
        "恢复实例必须生成不同身份"
    );
    assert!(
        data["snapshot"]["items"].as_array().unwrap().is_empty(),
        "旧内容不能进入新实例"
    );
}

#[tokio::test]
async fn test_user_input_stop_revokes_ticket_before_cancel_token_registration() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, mut sessions, sid) = make_user_input_session(&tmp).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let snapshot = crate::host::requests::handle_request(
        "session/input/snapshot",
        &json!({"sessionId":sid}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    crate::host::requests::handle_request(
        "session/input/enqueue",
        &make_user_input_request(
            &sid,
            snapshot["generation"].as_str().unwrap(),
            "00000000-0000-0000-0000-000000000001",
            "尚未开始",
        ),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let mailbox = cfg.session_manager.user_input_mailbox_for(&sid).unwrap();
    let ticket = mailbox.reserve_run().unwrap();
    let outcome = crate::host::notify::handle_notification(
        "session/cancel",
        &json!({"sessionId":sid}),
        &mut sessions,
        &cfg,
    )
    .await;
    assert!(mailbox.active_run_ticket().is_none());
    outcome.reclaim.expect("pending input reconciliation").await;
    crate::host::notify::persist_notification_effects(
        "session/cancel",
        &cfg,
        outcome.stop_targets,
        outcome.context_usage_invalidations,
    )
    .await;
    let thread = sessions[&sid].thread_id.clone();
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let stale = crate::host::prompt_dispatch::dispatch_prompt_turn_with_input(
        json!({"sessionId": sid, "requestId": ticket.id, "message": {"role": "user", "content": []}}),
        crate::host::PromptOrigin::QueuedUser,
        None,
        &Arc::new(tokio::sync::Mutex::new(sessions)),
        &Default::default(),
        &transport,
        &cfg,
        &sender,
        Some(crate::host::user_input::UserInputRun::new(ticket.clone())),
    ).await.unwrap();
    assert_eq!(stale, Value::Null);
    assert_eq!(
        cfg.session_resources
            .load_session_meta(&thread)
            .await
            .unwrap()
            .work_state,
        peri_acp_types::thread::WorkState::Stopped,
    );
    assert!(
        !mailbox
            .attach_attempt(&ticket, tokio_util::sync::CancellationToken::new())
            .await,
        "Stop 后旧 ticket 不能进入执行"
    );
    assert_eq!(
        mailbox.snapshot().await.items[0].state,
        peri_acp_types::session::UserInputState::Queued,
        "尚未领取的输入恢复为可取回"
    );
    assert!(
        mailbox.reserve_run().is_none(),
        "用户明确继续前不能自动复活"
    );
}

/// [回归测试] 长 prompt 持有执行锁时，真实 transport 上的队列操作仍须回复。
#[tokio::test]
async fn test_user_input_wire_control_responds_while_prompt_lock_is_held() {
    use crate::transport::AcpTransport;
    use tokio_util::sync::CancellationToken;
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, mut states, sid) = make_user_input_session(&tmp).await;
    let cfg = Arc::new(cfg);
    let (client, server) = crate::transport::mpsc::mpsc_transport_pair();
    let client = Arc::new(client);
    let server: Arc<dyn AcpTransport> = Arc::new(server);
    let mailbox = crate::host::user_input::ensure_mailbox(&sid, &cfg, &server)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    states.get_mut(&sid).unwrap().cancel_token = Some(cancel.clone());
    mailbox
        .attach_external_attempt(cancel, false)
        .await
        .unwrap();
    let generation = mailbox.snapshot().await.generation;
    let states = Arc::new(tokio::sync::Mutex::new(states));
    let prompt_lock = Arc::new(tokio::sync::Mutex::new(()));
    let _running_prompt = Arc::clone(&prompt_lock).lock_owned().await;
    let locks = Arc::new(tokio::sync::Mutex::new(HashMap::from([(
        sid.clone(),
        prompt_lock,
    )])));
    let task = tokio::spawn(async move {
        let (cont_tx, _cont_rx) = tokio::sync::mpsc::unbounded_channel();
        let cont_tx = Arc::new(cont_tx);
        let connection = Arc::new(tokio::sync::Mutex::new(
            crate::host::connection::ConnectionContext::new(false),
        ));
        let cancellation = CancellationToken::new();
        let recovery = crate::host::requests::tests::recovery_for(&cfg, &states, &cont_tx);
        crate::host::server_loop::ServerLoop {
            transport: &server,
            cfg: &cfg,
            sessions: &states,
            prompt_locks: &locks,
            cont_tx: &cont_tx,
            connection: &connection,
            connection_cancellation: &cancellation,
            recovery: &recovery,
        }
        .run()
        .await;
    });
    let initialized = client
        .send_request("initialize", queue_initialize_params())
        .await
        .expect("队列控制测试必须先完成 ACP v2 握手");
    assert_eq!(initialized["protocolVersion"], 2);
    assert_eq!(
        initialized["capabilities"]["_meta"]["peri.userInputQueue"],
        true
    );
    let id = "00000000-0000-0000-0000-000000000001";
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.send_request(
            "session/input/enqueue",
            make_user_input_request(&sid, &generation, id, "运行中排队"),
        ),
    )
    .await
    .expect("队列请求不能等待 prompt 锁")
    .unwrap();
    assert_eq!(
        reply["results"][0]["state"], "queued",
        "运行中普通输入只进入待发区"
    );
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.send_request(
            "session/input/takeback",
            json!({
                "sessionId": sid,
                "generation": generation,
                "commandId": "take-running",
                "inputId": id,
            }),
        ),
    )
    .await
    .expect("取回同样不能等待执行锁")
    .unwrap();
    assert_eq!(
        reply["takenBack"]["originalDraft"], "运行中排队",
        "真实 wire 应返回原文"
    );
    client.close();
    tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .expect("transport 关闭后 server loop 必须退出")
        .unwrap();
}

#[tokio::test]
async fn test_user_input_run_started_is_delivered_before_execution_can_continue() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, mut sessions, sid) = make_user_input_session(&tmp).await;
    let transport = Arc::new(MockTransport::default());
    let transport_dyn: Arc<dyn crate::transport::AcpTransport> = transport.clone();
    let initial = crate::host::requests::handle_request(
        "session/input/snapshot",
        &json!({"sessionId":sid}),
        &cfg,
        &mut sessions,
        &transport_dyn,
    )
    .await
    .unwrap();
    crate::host::requests::handle_request(
        "session/input/enqueue",
        &make_user_input_request(
            &sid,
            initial["generation"].as_str().unwrap(),
            "00000000-0000-0000-0000-000000000001",
            "需要审批的工作",
        ),
        &cfg,
        &mut sessions,
        &transport_dyn,
    )
    .await
    .unwrap();
    let mailbox = cfg.session_manager.user_input_mailbox_for(&sid).unwrap();
    let ticket = mailbox.reserve_run().unwrap();
    assert!(
        mailbox
            .attach_attempt(&ticket, tokio_util::sync::CancellationToken::new())
            .await
    );
    let notifications = crate::host::execution::ExecutionNotifications::from_params(
        &mut json!({"requestId":ticket.id}),
        crate::host::PromptOrigin::QueuedUser,
    )
    .unwrap();
    crate::host::user_input::publish_run_started(
        &sid,
        &mailbox,
        &ticket,
        &notifications,
        &cfg,
        &transport_dyn,
    )
    .await
    .unwrap();
    let started: Vec<_> = transport
        .notifications()
        .into_iter()
        .filter(|(method, payload)| {
            method == "session/update" && payload["update"]["state"] == "running"
        })
        .collect();
    assert_eq!(
        started.len(),
        1,
        "await 返回前必须有且仅有一个启动通知写入 transport"
    );
    assert_eq!(
        started[0].1["_meta"],
        json!({
            "peri.runKind": "queued", "peri.generation":mailbox.generation(), "peri.requestId":ticket.id
        })
    );
}

#[tokio::test]
async fn test_user_input_stdio_uses_same_short_control_requests() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio_util::sync::CancellationToken;
    let tmp = tempfile::TempDir::new().unwrap();
    let (mut cfg, states, sid) = make_user_input_session(&tmp).await;
    cfg.stdio_command_filter = true;
    let cfg = Arc::new(cfg);
    let (mut input, transport_read) = tokio::io::duplex(64 * 1024);
    let (transport_write, output) = tokio::io::duplex(64 * 1024);
    let server: Arc<dyn crate::transport::AcpTransport> =
        Arc::new(crate::transport::stdio::StdioTransport::from_reader_writer(
            transport_read,
            transport_write,
        ));
    let mailbox = crate::host::user_input::ensure_mailbox(&sid, &cfg, &server)
        .await
        .unwrap();
    mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let generation = mailbox.snapshot().await.generation;
    let task = tokio::spawn(async move {
        let states = Arc::new(tokio::sync::Mutex::new(states));
        let locks = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let (cont_tx, _cont_rx) = tokio::sync::mpsc::unbounded_channel();
        let cont_tx = Arc::new(cont_tx);
        let connection = Arc::new(tokio::sync::Mutex::new(
            crate::host::connection::ConnectionContext::new(false),
        ));
        let cancellation = CancellationToken::new();
        let recovery = crate::host::requests::tests::recovery_for(&cfg, &states, &cont_tx);
        crate::host::server_loop::ServerLoop {
            transport: &server,
            cfg: &cfg,
            sessions: &states,
            prompt_locks: &locks,
            cont_tx: &cont_tx,
            connection: &connection,
            connection_cancellation: &cancellation,
            recovery: &recovery,
        }
        .run()
        .await;
    });
    async fn exchange(
        input: &mut tokio::io::DuplexStream,
        lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
        id: u64,
        method: &str,
        params: Value,
    ) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        input.flush().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let line = lines
                    .next_line()
                    .await
                    .unwrap()
                    .expect("stdout 不应提前结束");
                let response: Value = serde_json::from_str(&line).unwrap();
                if response.get("id") == Some(&json!(id)) {
                    assert!(response.get("error").is_none(), "{method}: {response}");
                    break response;
                }
            }
        })
        .await
        .expect("stdio 控制请求必须及时回复")
    }
    let mut lines = BufReader::new(output).lines();
    let initialized = exchange(
        &mut input,
        &mut lines,
        100,
        "initialize",
        queue_initialize_params(),
    )
    .await;
    assert_eq!(initialized["result"]["protocolVersion"], 2);
    assert_eq!(
        initialized["result"]["capabilities"]["_meta"]["peri.userInputQueue"],
        true
    );
    let response = exchange(
        &mut input,
        &mut lines,
        101,
        "session/input/enqueue",
        make_user_input_request(
            &sid,
            &generation,
            "00000000-0000-0000-0000-000000000001",
            "stdio 原文\n第二行",
        ),
    )
    .await;
    assert_eq!(
        response["result"]["results"][0]["state"], "queued",
        "stdio 与 MPSC 保持相同入队行为"
    );
    assert_eq!(
        response["result"]["snapshot"]["items"][0]["originalDraft"], "stdio 原文\n第二行",
        "真实 JSON 行协议保留全文与换行"
    );
    drop(input);
    tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .expect("stdin EOF 应使宿主退出")
        .unwrap();
}

#[tokio::test]
async fn test_user_input_cancel_rejects_stale_ticket_without_cancelling_current_token() {
    use peri_agent::session::user_input_mailbox::UserInputAttemptOutcome;
    use tokio_util::sync::CancellationToken;
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, mut sessions, sid) = make_user_input_session(&tmp).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let initial = crate::host::requests::handle_request(
        "session/input/snapshot",
        &json!({"sessionId":sid}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let generation = initial["generation"].as_str().unwrap();
    let input_id = "00000000-0000-0000-0000-000000000001";
    crate::host::requests::handle_request(
        "session/input/enqueue",
        &make_user_input_request(&sid, generation, input_id, "继续这条"),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let mailbox = cfg.session_manager.user_input_mailbox_for(&sid).unwrap();
    let old = mailbox.reserve_run().unwrap();
    assert!(mailbox.attach_attempt(&old, CancellationToken::new()).await);
    mailbox.stop().await;
    mailbox
        .finish_attempt(&old, UserInputAttemptOutcome::Interrupted)
        .await;
    crate::host::requests::handle_request(
        "session/input/dispatch",
        &json!({
            "sessionId": sid,
            "generation": generation,
            "commandId": "resume",
            "inputIds": [input_id],
        }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let current = mailbox.reserve_run().unwrap();
    let current_cancel = CancellationToken::new();
    assert!(
        mailbox
            .attach_attempt(&current, current_cancel.clone())
            .await
    );
    sessions.get_mut(&sid).unwrap().cancel_token = Some(current_cancel.clone());
    let _ = crate::host::notify::handle_notification(
        "session/cancel",
        &json!({"sessionId":sid,"_meta":{"peri.generation":generation,"peri.requestId":old.id}}),
        &mut sessions,
        &cfg,
    )
    .await;
    assert!(
        !current_cancel.is_cancelled(),
        "旧 ticket 的迟到 Stop 不得取消新执行"
    );
    let _ = crate::host::notify::handle_notification(
        "session/cancel",
        &json!({"sessionId":sid,"_meta":{"peri.generation":generation,"peri.requestId":current.id}}),
        &mut sessions,
        &cfg,
    )
    .await;
    assert!(
        current_cancel.is_cancelled(),
        "当前 ticket 的 Stop 必须传到真实执行 token"
    );
}

/// [回归] 错误响应只带纯投影：不按 MQ 查询结果清理记录，也不推进 revision。
#[tokio::test]
async fn test_user_input_error_response_does_not_prune_or_bump_revision() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, mut sessions, sid) = make_user_input_session(&tmp).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let initial = crate::host::requests::handle_request(
        "session/input/snapshot",
        &json!({"sessionId": sid}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let generation = initial["generation"].as_str().unwrap().to_owned();
    let mailbox = cfg.session_manager.user_input_mailbox_for(&sid).unwrap();
    mailbox
        .attach_external_attempt(tokio_util::sync::CancellationToken::new(), false)
        .await
        .unwrap();
    let input_id = "00000000-0000-0000-0000-000000000009";
    crate::host::requests::handle_request(
        "session/input/enqueue",
        &make_user_input_request(&sid, &generation, input_id, "错误响应"),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();

    // 模拟 MQ 行在发送结果未确认时消失：旧错误响应会触发 snapshot 查询并清理记录。
    let inbox = cfg.session_manager.session_inbox_for(&sid).unwrap();
    let id = peri_acp_types::messages::MessageId::from(
        uuid::Uuid::parse_str(input_id).expect("test input id"),
    );
    assert!(matches!(
        inbox.queue().cancel_user_input(&id).await.unwrap(),
        peri_acp_types::session::MqCancelOutcome::Cancelled(_)
    ));
    let before = mailbox.snapshot().await;
    assert!(
        before.items.iter().any(|item| item.input_id == input_id),
        "待发记录必须存在"
    );

    let error = crate::host::requests::handle_request(
        "session/input/dispatch",
        &json!({
            "sessionId": sid,
            "generation": "stale-generation",
            "commandId": "stale-dispatch",
            "inputIds": [input_id],
        }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap_err();
    let snapshot = &error.data.as_ref().expect("错误响应必须附带快照")["snapshot"];
    assert_eq!(
        snapshot["revision"].as_u64().unwrap(),
        before.revision,
        "错误响应不得推进 revision"
    );
    assert!(
        snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["inputId"] == input_id),
        "错误响应不得清理尚未确认的待发记录"
    );
}

/// [回归] 父轮结束后，子任务 Started/Stopped 仍经会话级订阅送达 TUI。
#[tokio::test]
async fn child_lifecycle_events_reach_agent_event_without_active_turn() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (cfg, _, sid) = make_user_input_session(&tmp).await;
    let transport = Arc::new(MockTransport::default());
    let wire: Arc<dyn crate::transport::AcpTransport> = transport.clone();
    crate::host::user_input::ensure_mailbox(&sid, &cfg, &wire)
        .await
        .unwrap();
    let child_id = "child-7";
    let stream = peri_acp_types::event::ChildEventStream::new(
        child_id.into(),
        peri_acp_types::session::ExecutionBinding {
            turn_id: peri_acp_types::session::TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        },
    );
    let source = peri_acp_types::runtime::UnstampedEvent::new(
        "parent-turn",
        child_id,
        None,
        peri_acp_types::identity::EventDeliveryClass::Critical,
    );
    for event in [
        peri_acp_types::event::ExecutorEvent::SubagentStarted {
            agent_name: "worker".into(),
            instance_id: child_id.into(),
            is_background: true,
            parent_tool_call_id: None,
        },
        peri_acp_types::event::ExecutorEvent::SubagentStopped {
            agent_name: "worker".into(),
            instance_id: child_id.into(),
            result: "done".into(),
            is_error: false,
            subagent_failure: None,
        },
    ] {
        cfg.controller
            .publish_event(&sid, &source, stream.wrap(event));
    }
    peri_time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let received: Vec<Value> = transport
                .notifications()
                .into_iter()
                .filter_map(|(method, payload)| (method == "peri/agent_event").then_some(payload))
                .collect();
            if received.len() == 2 {
                for (payload, expected) in received
                    .iter()
                    .zip(["subagent_started", "subagent_stopped"])
                {
                    assert_eq!(payload["sessionId"].as_str(), Some(sid.as_str()));
                    assert_eq!(payload["event"]["type"].as_str(), Some(expected));
                    let origin: peri_acp_types::event::ChildEventOrigin =
                        serde_json::from_value(payload["_meta"]["peri"]["childRun"].clone())
                            .expect("child origin 必须保留在 wire 上");
                    assert_eq!(origin.child_thread_id, child_id);
                }
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("父轮结束后 Started/Stopped 仍须送达 peri/agent_event");
}
