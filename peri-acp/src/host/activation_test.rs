use crate::host::requests::tests::MockTransport;
use crate::host::AcpServerConfig;
use crate::host::{PromptLocks, SharedSessions};
use crate::provider::LlmProvider;
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session::{MessageKind, MessageSource, QueuedMessage};

use peri_acp_types::tasks::BgTaskKind;
use peri_acp_types::tasks::BgTaskRegistration;
use peri_acp_types::thread::{ThreadId, WorkState};
use serde_json::json;
use serial_test::serial;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// 最小 tracing 捕获（与 `host/diagnostics_test.rs` 同形）：断言重查 warn 可观察。
#[derive(Clone, Default)]
struct LogBuffer {
    bytes: Arc<std::sync::Mutex<Vec<u8>>>,
    changed: Arc<std::sync::Condvar>,
}

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes.lock().unwrap().extend_from_slice(bytes);
        self.changed.notify_all();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8(self.bytes.lock().unwrap().clone()).unwrap()
    }

    fn wait_for(&self, message: &str) {
        let (bytes, _) = self
            .changed
            .wait_timeout_while(
                self.bytes.lock().unwrap(),
                Duration::from_secs(5),
                |bytes| !String::from_utf8_lossy(bytes).contains(message),
            )
            .unwrap();
        assert!(
            String::from_utf8_lossy(&bytes).contains(message),
            "{message}"
        );
    }

    fn warn_subscriber(&self) -> impl tracing::Subscriber + Send + Sync {
        let buffer = self.clone();
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || buffer.clone())
            .finish()
    }
}

/// 注入真实 SQLite 瞬时故障：查询期间模板表不存在。
async fn rename_mq_table(path: &std::path::Path, from: &str, to: &str) {
    use sqlx::Connection as _;

    let mut connection = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(path),
    )
    .await
    .unwrap();
    // 表名来自本文件常量，非外部输入。
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE {from} RENAME TO {to}"
    )))
    .execute(&mut connection)
    .await
    .unwrap();
    drop(connection);
}

struct ActivationHarness {
    recorded: Arc<MockTransport>,
    cfg: Arc<AcpServerConfig>,
    sessions: SharedSessions,
    session_id: String,
    transport: Arc<dyn crate::transport::AcpTransport>,
    locks: PromptLocks,
    sender: Arc<mpsc::UnboundedSender<crate::session::executor::ContinuationRequest>>,
    receiver: Option<mpsc::UnboundedReceiver<crate::session::executor::ContinuationRequest>>,
    task_tickets: std::sync::Mutex<HashMap<String, peri_acp_types::tasks::TaskRegistrationTicket>>,
    _server: mockito::ServerGuard,
    _mock: mockito::Mock,
    _directory: tempfile::TempDir,
}

impl ActivationHarness {
    async fn new() -> Self {
        let mut server = mockito::Server::new_async().await;
        let mock = server.mock("POST", mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body("data: {\"id\":\"test-response\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
            .create_async().await;
        let base_url = server.url();
        let harness = Self::assemble(&base_url, server, mock).await;
        harness.pin_fixture_title().await;
        harness
    }

    /// 由测试自控模型端点的 harness：首个请求何时响应由调用方决定。
    async fn with_base_url(base_url: &str) -> Self {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", mockito::Matcher::Any)
            .with_status(200)
            .create_async()
            .await;
        let harness = Self::assemble(base_url, server, mock).await;
        harness.pin_fixture_title().await;
        harness
    }

    /// these fixtures exercise admission and activation, not naming. Pin a title so the
    /// asynchronous title worker returns before its own model call and cannot consume the
    /// fixture's single scripted response. `session_title_ingress_test` assembles directly
    /// to keep naming observable.
    async fn pin_fixture_title(&self) {
        self.cfg
            .session_resources
            .set_title_if_absent(&self.session_id, "fixture session")
            .await
            .expect("pin fixture session title");
    }

    async fn assemble(base_url: &str, server: mockito::ServerGuard, mock: mockito::Mock) -> Self {
        Self::assemble_with_meta_harness(base_url, server, mock, None).await
    }

    /// 允许测试在冻结前写入 `config.meta_harness`：会话准入时的策略值进入 frozen。
    async fn assemble_with_meta_harness(
        base_url: &str,
        server: mockito::ServerGuard,
        mock: mockito::Mock,
        meta_harness: Option<std::collections::HashMap<String, bool>>,
    ) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut provider = crate::host::requests::tests::make_provider_config(
            "local", "openai", "test", "gpt-test",
        );
        provider.base_url = base_url.to_string();
        let mut config = crate::host::requests::tests::make_peri_config_with_provider(provider);
        config.config.meta_harness = meta_harness;
        let provider = LlmProvider::from_config(&config).unwrap();
        let server_config =
            crate::host::requests::tests::make_server_config(config, provider, &directory).await;
        let cfg = Arc::new(server_config);
        let mut sessions = HashMap::new();
        let session_id = crate::host::requests::tests::register_session_with_history(
            &mut sessions,
            directory.path().to_str().unwrap(),
            &cfg,
        )
        .await;
        let frozen = crate::host::requests::tests::frozen_snapshot_bytes(&cfg, &session_id)
            .await
            .unwrap();
        sessions.get_mut(&session_id).unwrap().frozen =
            Some(crate::session::frozen_snapshot::decode_frozen_snapshot(&frozen).unwrap());
        cfg.session_manager
            .ensure_session(&session_id, directory.path().to_str().unwrap());
        cfg.session_manager.ensure_session_caps(&session_id);
        let (sender, receiver) = mpsc::unbounded_channel();
        let recorded = Arc::new(MockTransport::default());
        Self {
            cfg,
            sessions: Arc::new(tokio::sync::Mutex::new(sessions)),
            session_id,
            transport: recorded.clone(),
            recorded,
            locks: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            sender: Arc::new(sender),
            receiver: Some(receiver),
            task_tickets: std::sync::Mutex::new(HashMap::new()),
            _server: server,
            _mock: mock,
            _directory: directory,
        }
    }

    fn listen(&self) {
        crate::host::activation::ensure_listener(
            &self.session_id,
            &self.sessions,
            &self.cfg,
            &self.sender,
        )
        .unwrap();
    }

    /// 夹具 SQLite 文件：用于注入真实的瞬时存储故障。
    fn db_path(&self) -> std::path::PathBuf {
        self._directory.path().join("threads.db")
    }

    async fn complete_child(&self, task_id: &str) {
        self.complete_task(task_id, BgTaskKind::Agent, true).await;
    }

    /// `settle_completed` 是同步阻塞能力面：它要等终态投递真实提交才返回。在
    /// current-thread 测试 runtime 上直接调用会挡住 sqlx 连接归还，投递桥随后在
    /// sqlx 默认 30s `acquire_timeout` 后 `PoolTimedOut`（被映射为 store unavailable）。
    /// 这里还原会话持有的具体 manager，改走 awaited 版本（交给阻塞池，语义不变）。
    async fn complete_task(&self, task_id: &str, kind: BgTaskKind, success: bool) {
        let tasks = self
            .cfg
            .session_manager
            .get_session(&self.session_id)
            .unwrap()
            .task_manager
            .clone();
        let ticket = self
            .task_tickets
            .lock()
            .unwrap()
            .entry(task_id.into())
            .or_insert_with(|| {
                tasks
                    .register(BgTaskRegistration {
                        task_id: task_id.into(),
                        kind,
                        summary: "child".into(),
                        pid: None,
                        kill: None,
                    })
                    .unwrap()
            })
            .clone();
        tasks.confirm_external_execution_stopped(&ticket);
        let callback = peri_agent::session::bg_complete::session_bg_complete_callback(
            Arc::new(self.cfg.session_manager.clone()),
            self.session_id.clone(),
        );
        // trait upcasting：`TaskManager`（端口）→ `Arc<dyn Any + Send + Sync>` → 具体类型。
        let concrete: Arc<peri_agent::agent::async_tasks::TaskManager> = {
            let any: Arc<dyn std::any::Any + Send + Sync> = tasks.clone();
            any.downcast::<peri_agent::agent::async_tasks::TaskManager>()
                .expect("activation harness requires the peri-agent task manager")
        };
        let active = concrete.active_count();
        concrete
            .settle_completed_awaited(
                &ticket,
                peri_acp_types::event::BackgroundTaskResult {
                    task_id: task_id.into(),
                    agent_name: "child".into(),
                    prompt_summary: "child".into(),
                    success,
                    output: if success {
                        "late child result".into()
                    } else {
                        "late task error".into()
                    },
                    tool_calls_count: 0,
                    duration_ms: 1,
                    child_thread_id: None,
                    timed_out: false,
                    subagent_failure: None,
                    shell_output: None,
                },
                callback,
            )
            .await
            .unwrap();
        assert_eq!(
            concrete.active_count() + 1,
            active,
            "结算只应移除本次完成的任务"
        );
    }
}

#[path = "session_title_ingress_test.rs"]
mod session_title_ingress_tests;

#[path = "execution_test.rs"]
mod execution_tests;

#[path = "error_activation_test.rs"]
mod error_activation_tests;

#[path = "budget_activation_test.rs"]
mod budget_activation_tests;

#[path = "admission_activation_test.rs"]
mod admission_activation_tests;

#[path = "stop_activation_test.rs"]
mod stop_activation_tests;

#[path = "steer_activation_test.rs"]
mod steer_activation_tests;

#[tokio::test]
#[serial]
async fn late_child_result_restarts_completed_host_run_and_commits_result() {
    let mut harness = ActivationHarness::new().await;
    let mut events = harness.cfg.controller.subscribe();
    let receiver = harness.receiver.take().unwrap();
    harness
        .cfg
        .host_task_spawner
        .spawn(
            crate::host::task_scope::HostTaskOwnerKind::Host,
            crate::host::task_scope::HostTaskKind::ContinuationScheduler,
            crate::host::continuation::run_continuation_scheduler(
                receiver,
                harness.sessions.clone(),
                harness.locks.clone(),
                harness.cfg.clone(),
                harness.transport.clone(),
                Arc::downgrade(&harness.sender),
                harness.cfg.host_task_spawner.clone(),
                harness.cfg.host_task_spawner.shutdown_token(),
            ),
        )
        .unwrap();
    let ticket = harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .task_manager
        .register(BgTaskRegistration {
            task_id: "late-child".into(),
            kind: BgTaskKind::Agent,
            summary: "pending child".into(),
            pid: None,
            kill: None,
        })
        .unwrap();
    harness
        .task_tickets
        .lock()
        .unwrap()
        .insert("late-child".into(), ticket);
    let prompt_cfg = harness.cfg.clone();
    let prompt_sessions = harness.sessions.clone();
    let prompt_locks = harness.locks.clone();
    let prompt_transport = harness.transport.clone();
    let prompt_sender = harness.sender.clone();
    let prompt_session_id = harness.session_id.clone();
    let prompt = tokio::spawn(async move {
        crate::host::dispatch_prompt_turn(
            json!({"sessionId": prompt_session_id, "message": {"role": "user", "content": "continue"}}),
            crate::host::PromptOrigin::User, None, &prompt_sessions, &prompt_locks, &prompt_transport, &prompt_cfg, &prompt_sender,
        ).await.unwrap()
    });
    let response = tokio::time::timeout(Duration::from_secs(10), prompt)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
    assert!(harness.sessions.lock().await[&harness.session_id]
        .cancel_token
        .is_none());
    let notifications = harness.recorded.notifications();
    let idle = notifications
        .iter()
        .find(|(method, params)| {
            method == "session/update" && params["update"]["stopReason"] == "end_turn"
        })
        .expect("后台任务尚未结束时也必须发布终态");
    assert_eq!(idle.1["_meta"]["peri.pendingContinuation"], true);
    harness.complete_child("late-child").await;
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut starts = 0;
        while starts < 2 {
            let event = events.recv().await.unwrap();
            if event.envelope.session_id == harness.session_id
                && matches!(event.event, Some(ExecutorEvent::AttemptStarted { .. }))
            {
                starts += 1;
            }
        }
        loop {
            let history = harness
                .cfg
                .session_resources
                .load_session_history(&harness.session_id)
                .await
                .unwrap();
            if history.iter().any(|payload| {
                peri_acp_types::store::serialize_persisted_payload(payload)
                    .unwrap()
                    .contains("late child result")
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("late completion must autonomously start another turn and commit its reminder");
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

#[tokio::test]
#[serial]
async fn listener_rechecks_existing_work_and_does_not_activate_info() {
    let mut harness = ActivationHarness::new().await;
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    queue
        .push_async(QueuedMessage::new(
            MessageKind::Info,
            MessageSource::SystemInjected,
            BaseMessage::human("passive"),
        ))
        .await;
    harness.listen();
    tokio::task::yield_now().await;
    assert!(harness.receiver.as_mut().unwrap().try_recv().is_err());
    harness.complete_child("already-pending").await;
    let request = tokio::time::timeout(
        Duration::from_secs(2),
        harness.receiver.as_mut().unwrap().recv(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!request.recovery);
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

#[tokio::test]
#[serial]
async fn empty_queued_continuation_does_not_block_the_next_child_result() {
    let harness = ActivationHarness::new().await;
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    harness.complete_child("first-child").await;
    let request = crate::session::executor::ContinuationRequest {
        session_id: harness.session_id.clone(),
        recovery: false,
    };
    let epoch = {
        let mut sessions = harness.sessions.lock().await;
        crate::host::continuation::take_continuation_for_request(
            sessions.get_mut(&harness.session_id).unwrap(),
            &request,
        )
        .unwrap()
    };
    assert_eq!(queue.drain_all_async().await.len(), 1);
    let params =
        json!({"sessionId": harness.session_id, "message": {"role": "user", "content": []}});
    let empty = crate::host::dispatch_prompt_turn(
        params.clone(),
        crate::host::PromptOrigin::Continuation { recovery: false },
        Some(epoch),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap();
    assert!(empty.is_null());
    harness.complete_child("next-child").await;
    let next_epoch = {
        let mut sessions = harness.sessions.lock().await;
        crate::host::continuation::take_continuation_for_request(
            sessions.get_mut(&harness.session_id).unwrap(),
            &request,
        )
    };
    assert_eq!(next_epoch, Some(epoch), "空跑不能永久占用下一次续跑准入");
    let response = crate::host::dispatch_prompt_turn(
        params,
        crate::host::PromptOrigin::Continuation { recovery: false },
        next_epoch,
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
    assert!(queue.is_empty().await.expect("test MQ len"));
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

#[tokio::test]
#[serial]
async fn new_result_after_cancelled_continuation_still_activates() {
    let mut harness = ActivationHarness::new().await;
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    {
        let mut sessions = harness.sessions.lock().await;
        sessions.get_mut(&harness.session_id).unwrap().cancel_token =
            Some(CancellationToken::new());
        let _ = crate::host::notify::handle_notification(
            "session/cancel",
            &json!({"sessionId": harness.session_id}),
            &mut sessions,
            &harness.cfg,
        )
        .await;
        sessions.get_mut(&harness.session_id).unwrap().cancel_token = None;
    }
    harness.complete_child("cancelled-parent-child").await;
    harness.listen();
    let request = tokio::time::timeout(
        Duration::from_secs(2),
        harness.receiver.as_mut().unwrap().recv(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!request.recovery);
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    queue.drain_all_async().await;
    {
        let mut sessions = harness.sessions.lock().await;
        let state = sessions.get_mut(&harness.session_id).unwrap();
        assert!(
            crate::host::continuation::take_continuation_for_request(state, &request).is_some()
        );
        state.continuation_in_flight = true;
        state.cancel_token = Some(CancellationToken::new());
        let _ = crate::host::notify::handle_notification(
            "session/cancel",
            &json!({"sessionId": harness.session_id}),
            &mut sessions,
            &harness.cfg,
        )
        .await;
        let state = sessions.get_mut(&harness.session_id).unwrap();
        state.continuation_in_flight = false;
        state.cancel_token = None;
    }
    harness.complete_child("after-continuation-stop").await;
    let next = tokio::time::timeout(
        Duration::from_secs(2),
        harness.receiver.as_mut().unwrap().recv(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(next.session_id, harness.session_id);
    assert!(!next.recovery);
    assert!(queue
        .has_pending_defer(&MessageSource::SubAgentComplete)
        .await
        .expect("test MQ defer"));
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

/// 一次查询错误不能耗尽唯一唤醒：listener 必须重查并最终处理 Workflow 提醒。
#[tokio::test]
#[serial]
async fn activation_query_error_is_retried_until_the_reminder_is_processed() {
    use sqlx::Connection as _;

    let mut harness = ActivationHarness::new().await;
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::WorkflowComplete,
            BaseMessage::human("workflow finished"),
        ))
        .await;

    // 先让 listener 消费唤醒，再停在 sessions 锁上：故障发生在查询之前，且不是新唤醒。
    let sessions = harness.sessions.clone();
    let held = sessions.lock().await;
    harness.listen();
    tokio::task::yield_now().await;

    let db_path = harness.db_path();
    let mut connection = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&db_path),
    )
    .await
    .unwrap();
    sqlx::query("ALTER TABLE thread_mq RENAME TO thread_mq_offline")
        .execute(&mut connection)
        .await
        .unwrap();
    drop(connection);
    drop(held);

    // 故障窗口内不得把错误当成「没有工作」而发出 continuation。
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(
        harness.receiver.as_mut().unwrap().try_recv().is_err(),
        "存储不可用时不得发出 continuation"
    );

    let mut connection = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&db_path),
    )
    .await
    .unwrap();
    sqlx::query("ALTER TABLE thread_mq_offline RENAME TO thread_mq")
        .execute(&mut connection)
        .await
        .unwrap();
    drop(connection);

    let request = tokio::time::timeout(
        Duration::from_secs(5),
        harness.receiver.as_mut().unwrap().recv(),
    )
    .await
    .expect("listener 必须在故障恢复后重查")
    .unwrap();
    assert!(!request.recovery, "Workflow 提醒必须作为 MQ 工作被处理");
    assert_eq!(
        queue
            .query(peri_acp_types::session::MqFilter::default())
            .await
            .unwrap()
            .len(),
        1,
        "调度只产生 continuation，提醒仍留给 turn 消费"
    );
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

#[tokio::test]
#[serial]
async fn pending_continuation_query_failure_is_unknown_not_pending() {
    use crate::host::pending_continuation::PendingContinuationProbe;
    use crate::session::event_sink::{EventSink, TransportEventSink};

    let harness = ActivationHarness::new().await;
    let manager = &harness.cfg.session_manager;
    manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    let probe = PendingContinuationProbe::new(&harness.sessions, &harness.cfg);
    assert!(!probe.pending_continuation(&harness.session_id).await);
    let sink = TransportEventSink::new(harness.transport.clone(), manager.caps_registry())
        .with_pending_continuation(probe);
    let db_path = harness.db_path();
    rename_mq_table(&db_path, "thread_mq", "thread_mq_offline").await;
    sink.push_done(&harness.session_id, "error", Some("failed"))
        .await;
    rename_mq_table(&db_path, "thread_mq_offline", "thread_mq").await;
    sink.push_done(&harness.session_id, "end_turn", Some("settled"))
        .await;
    let messages = harness.recorded.notifications();
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages[0].1["_meta"]["peri.pendingContinuation"], false,
        "查询失败是未知，不得折算为已确认待续跑"
    );
    assert_eq!(messages[1].1["_meta"]["peri.pendingContinuation"], false);
    manager.pre_close_session(&harness.session_id);
}

/// 取消唤醒是边沿事件：同一已取消令牌在重复 MQ 唤醒下只提示一次调度器。
#[tokio::test]
#[serial]
async fn cancelled_recovery_wake_is_edge_triggered_once() {
    let mut harness = ActivationHarness::new().await;
    let manager = &harness.cfg.session_manager;
    let runtime = manager.get_session(&harness.session_id).unwrap();
    runtime.activation.allow();
    let parent = ThreadId::from(harness.session_id.clone());
    let child = ThreadId::from("recovered-child".to_owned());
    let cancel = CancellationToken::new();
    assert!(runtime.record_recovery_parent(parent.clone(), None, &[]));
    let task_manager = runtime.task_manager.clone();
    let registered = runtime
        .register_recovery_task(
            parent,
            harness.session_id.clone(),
            child,
            cancel.clone(),
            &task_manager,
        )
        .expect("test recovery task registration");
    assert!(registered);
    cancel.cancel();

    harness.listen();
    let first = tokio::time::timeout(
        Duration::from_secs(2),
        harness.receiver.as_mut().unwrap().recv(),
    )
    .await
    .expect("cancellation edge must wake the continuation scheduler")
    .unwrap();
    assert_eq!(first.session_id, harness.session_id);

    let queue = manager.v2_queue_for(&harness.session_id).unwrap();
    for _ in 0..5 {
        queue.request_recheck();
        tokio::task::yield_now().await;
    }
    assert!(
        tokio::time::timeout(
            Duration::from_millis(200),
            harness.receiver.as_mut().unwrap().recv(),
        )
        .await
        .is_err(),
        "repeated wake signals must not re-emit the cancellation request"
    );
    manager.pre_close_session(&harness.session_id);
}

include!("activation_test_part2_test.rs");
