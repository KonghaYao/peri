//! 冷 child 恢复（设计 §3/§4、§9「主会话 idle、async child working」）：
//! 独立装配、逐 thread 提醒、父级结果通知与幂等/Stop/装配失败分类。
//!
//! 与 `recovery_behavior_test.rs` 同夹具；本文件只覆盖 child 路径。

use super::parent_binding_tests;
use crate::host::recovery;
use crate::host::recovery::admission_gate;
use crate::host::recovery::ChildTurnOutcome;
use crate::host::requests::tests::recovery_tests::RecoveryHarness;

use peri_acp_types::recovery::RecoverySkipReason;
use peri_acp_types::recovery::SessionRecovery;
use peri_acp_types::session::{MessageKind, MessageSource};

use peri_acp_types::thread::{AgentStatus, ThreadId, WorkState};
use std::sync::Arc;
use std::time::Duration;

/// 该 thread 的 MQ 行（不按来源过滤）。
async fn entries(harness: &RecoveryHarness, thread: &str) -> Vec<peri_acp_types::session::MqEntry> {
    harness
        .queue(thread)
        .query(peri_acp_types::session::MqFilter::default())
        .await
        .unwrap()
}

/// 父 thread 收到的结果通知（`SubAgentComplete` 来源）。
pub(super) async fn parent_notices(
    harness: &RecoveryHarness,
    parent: &str,
) -> Vec<peri_acp_types::session::MqEntry> {
    entries(harness, parent)
        .await
        .into_iter()
        .filter(|entry| entry.source == MessageSource::SubAgentComplete)
        .collect()
}

/// 只信 wire 事实：本次 turn 的模型输出以 `child` 的 session id 流出。
fn child_streamed(harness: &RecoveryHarness, child: &str) -> bool {
    harness
        .recorded
        .notifications()
        .iter()
        .any(|(method, params)| {
            method == "session/update"
                && params["sessionId"] == child
                && params["update"]["sessionUpdate"] == "agent_message_chunk"
                && params.to_string().contains("recovered")
        })
}

/// child 的持久事实：终态与续跑意图。
pub(super) async fn settled_meta(
    harness: &RecoveryHarness,
    thread: &str,
) -> peri_acp_types::thread::ThreadMeta {
    harness
        .cfg
        .session_resources
        .load_session_meta(&thread.to_owned())
        .await
        .unwrap()
}

/// 直接写 `agent_status`：模拟「终态已提交、工作意图仍是 working」的残留。
async fn set_agent_status(harness: &RecoveryHarness, thread: &str, status: AgentStatus) {
    harness
        .cfg
        .session_resources
        .update_session_meta(
            &thread.to_owned(),
            &peri_acp_types::session_resources::SessionMetaPatch {
                status: Some(status),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

/// 改写 child 的投递目标；`None` 模拟缺失目标的脏数据。
async fn set_completion_target(harness: &RecoveryHarness, thread: &str, target: Option<&str>) {
    harness
        .cfg
        .session_resources
        .update_session_meta(
            &thread.to_owned(),
            &peri_acp_types::session_resources::SessionMetaPatch {
                config: Some(Some(
                    peri_acp_types::thread::with_completion_target(None, target).unwrap(),
                )),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

async fn set_cwd(db_path: &std::path::Path, thread: &str, cwd: &str) {
    use sqlx::Connection as _;
    let mut connection = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(db_path),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE threads SET cwd = ?1 WHERE id = ?2")
        .bind(cwd)
        .bind(thread)
        .execute(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
}

/// 只含收件地址与种子的结算投递（父级未 live，不含运行登记）。
pub(super) fn delivery(
    parent: &str,
    seed: Option<peri_acp_types::messages::MessageId>,
) -> crate::session::RecoveryDelivery {
    crate::session::RecoveryDelivery {
        parent: ThreadId::from(parent.to_owned()),
        seed,
        children: Arc::from([]),
        task: None,
    }
}

/// 1c. 终态 child 残留 `working`：不冷恢复、不注提醒、不调用模型。
///
/// 终态由领域结果提交；残留的 `working` 只表示旧执行没写收尾，不是待继续。
#[tokio::test]
async fn terminal_child_with_residual_working_is_not_recovered() {
    for status in [
        AgentStatus::Done,
        AgentStatus::Cancelled,
        AgentStatus::Error,
    ] {
        let mut harness = RecoveryHarness::new().await;
        let root = harness.thread_id.clone();
        harness.add_child(&root, "child-b", &root).await;
        harness.set_working("child-b").await;
        set_agent_status(&harness, "child-b", status).await;
        harness.spawn_continuation_scheduler();
        let recovery = harness.recovery();

        let report = recovery.enter(&root).await.expect("恢复准备必须成功");
        assert!(
            report.recovered.is_empty(),
            "{status:?}: 终态 child 不得被恢复：{report:?}"
        );
        assert!(
            report
                .skipped
                .contains(&peri_acp_types::recovery::RecoverySkip {
                    thread_id: "child-b".to_owned(),
                    reason: RecoverySkipReason::Idle,
                }),
            "{status:?}: 终态按空闲跳过：{report:?}"
        );
        assert!(
            harness.recovery_rows("child-b").await.is_empty(),
            "{status:?}: 终态 child 不得收到恢复提醒"
        );
        assert!(
            harness.sessions.lock().await.get("child-b").is_none(),
            "{status:?}: 终态 child 不得装配运行实例"
        );
        assert!(
            harness.cfg.session_manager.get_session("child-b").is_none(),
            "{status:?}: 终态 child 不得登记 manager"
        );

        recovery.launch(&report).await;
        assert!(
            !harness._mock.matched(),
            "{status:?}: 终态 child 不得调用模型"
        );
    }
}

/// 1d. 终态根残留 `working`：同样不续跑、不注入提醒。
#[tokio::test]
async fn terminal_root_with_residual_working_is_not_recovered() {
    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.set_working(&root).await;
    set_agent_status(&harness, &root, AgentStatus::Error).await;
    harness.spawn_continuation_scheduler();
    let recovery = harness.recovery();

    let report = recovery.enter(&root).await.expect("恢复准备必须成功");
    assert!(report.recovered.is_empty(), "终态根不得被恢复：{report:?}");
    assert!(
        harness.recovery_rows(&root).await.is_empty(),
        "终态根不得收到恢复提醒"
    );
    recovery.launch(&report).await;
    assert!(!harness._mock.matched(), "终态根不得调用模型");
}

/// 1. 根 `idle` + child `working`：只跑 child 一个 turn，父 MQ 收到带
///    `ensure_processing` 的结果通知，父级工作意图被提升。
#[tokio::test]
async fn idle_root_recovers_working_child_and_only_the_child_runs_a_turn() {
    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-b", &root).await;
    harness.set_working("child-b").await;
    harness.spawn_continuation_scheduler();
    let recovery = harness.recovery();

    let report = recovery.enter(&root).await.expect("恢复准备必须成功");
    assert_eq!(report.recovered, vec!["child-b".to_owned()]);
    assert_eq!(
        report.skipped,
        vec![peri_acp_types::recovery::RecoverySkip {
            thread_id: root.clone(),
            reason: RecoverySkipReason::Idle,
        }],
        "根 idle 只报告跳过，不注入"
    );
    assert!(
        harness.recovery_rows(&root).await.is_empty(),
        "child 的提醒不得写进父队列"
    );
    assert_eq!(harness.recovery_rows("child-b").await.len(), 1);
    assert!(!harness._mock.matched(), "准备阶段不得调用模型");

    recovery.launch(&report).await;
    crate::host::requests::tests::recovery_tests::wait_for(
        "父 MQ 收到子任务结果通知",
        || async { !parent_notices(&harness, &root).await.is_empty() },
    )
    .await;
    // 全流程只允许一次模型请求：根 idle，只有 child 跑了一个 turn。
    harness._mock.assert_async().await;
    assert!(
        child_streamed(&harness, "child-b"),
        "结果必须从 child 的会话流出"
    );
    crate::host::requests::tests::recovery_tests::wait_for(
        "child 的恢复提醒被 Receive 移交",
        || async { harness.recovery_rows("child-b").await.is_empty() },
    )
    .await;

    let notices = parent_notices(&harness, &root).await;
    assert_eq!(notices.len(), 1, "只允许一条结果通知");
    assert_eq!(notices[0].kind, MessageKind::Defer);
    assert!(
        notices[0].policy.ensures_processing(),
        "恢复结果与普通后台结果一致，允许推动父级处理"
    );
    assert!(
        harness.queue(&root).has_ensure_processing().await.unwrap(),
        "父级 MQ 保留可处理的结果行"
    );
    assert_eq!(
        settled_meta(&harness, &root).await.work_state,
        WorkState::Working,
        "结果接纳把父级 idle 提升为 working"
    );
    // 父级从未在本进程跑过 turn：没有 activation listener 可唤醒，下一次进入
    // 沿 durable working + ensure_processing 行继续处理（明确边界）。
    assert!(
        !harness.listener_started(&root),
        "父级不因 child 建立执行监听"
    );
    let body = crate::host::requests::tests::recovery_tests::reminder_body(&notices[0]);
    assert!(body.contains("child-b"), "通知必须指明来源 thread：{body}");
    assert!(
        body.contains("\nresult:\nrecovered\n"),
        "父级须直接读到本轮模型回复，不能只收到回查指针：{body}"
    );
    // child 的收尾是 durable 的：正常结束后不再有自动续跑意图。
    let meta = settled_meta(&harness, "child-b").await;
    assert_eq!(
        meta.work_state,
        WorkState::Idle,
        "child turn 结束后不得残留 working"
    );
    assert_eq!(
        meta.agent_status,
        AgentStatus::Done,
        "恢复 child 的 end_turn 必须提交 Done 终态"
    );
}

/// 1b. 根与 child 同为 `working`：各自启动自己的 turn，不相互顶替。
#[tokio::test]
async fn working_root_and_child_each_launch_their_own_turn() {
    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-b", &root).await;
    harness.set_working(&root).await;
    harness.set_working("child-b").await;
    harness.spawn_continuation_scheduler();
    let recovery = harness.recovery();

    let report = recovery.enter(&root).await.unwrap();
    let mut recovered = report.recovered.clone();
    recovered.sort();
    let mut expected = vec![root.clone(), "child-b".to_owned()];
    expected.sort();
    assert_eq!(recovered, expected);

    recovery.launch(&report).await;
    crate::host::requests::tests::recovery_tests::wait_for(
        "根与 child 各跑一个 turn",
        || async { child_streamed(&harness, &root) && child_streamed(&harness, "child-b") },
    )
    .await;
    crate::host::requests::tests::recovery_tests::wait_for(
        "两个 thread 的提醒都被移交",
        || async {
            harness.recovery_rows(&root).await.is_empty()
                && harness.recovery_rows("child-b").await.is_empty()
        },
    )
    .await;
}

/// 2. 嵌套 `A(idle) → B(idle) → C(working)`：只恢复 C，A/B 无模型请求，
///    结果只投给 C 的直接父 B。
#[tokio::test]
async fn nested_idle_chain_recovers_only_the_working_leaf() {
    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-b", &root).await;
    harness.add_child("child-b", "child-c", &root).await;
    harness.set_working("child-c").await;
    harness.spawn_continuation_scheduler();
    let recovery = harness.recovery();

    let report = recovery.enter(&root).await.unwrap();
    assert_eq!(report.recovered, vec!["child-c".to_owned()]);
    let frozen = harness.sessions.lock().await["child-c"]
        .frozen
        .clone()
        .unwrap();
    assert!(!crate::session::board_capability_enabled(&frozen));
    assert!(!peri_acp_types::meta_harness::ChainSlot::SubAgent
        .enabled(&frozen.meta_harness().disabled_middlewares));
    assert_eq!(
        report
            .skipped
            .iter()
            .map(|skip| (skip.thread_id.as_str(), skip.reason))
            .collect::<Vec<_>>(),
        [(root.as_str(), RecoverySkipReason::Idle)],
        "B 不是候选（idle）只体现在范围里，不产生逐项报告"
    );
    assert!(harness.recovery_rows(&root).await.is_empty());
    assert!(harness.recovery_rows("child-b").await.is_empty());
    assert_eq!(harness.recovery_rows("child-c").await.len(), 1);

    recovery.launch(&report).await;
    crate::host::requests::tests::recovery_tests::wait_for(
        "C 的直接父收到结果通知",
        || async { !parent_notices(&harness, "child-b").await.is_empty() },
    )
    .await;
    harness._mock.assert_async().await;
    assert!(child_streamed(&harness, "child-c"));
    assert!(
        parent_notices(&harness, &root).await.is_empty(),
        "结果不统一转投 root"
    );
}

#[tokio::test]
async fn recovered_lead_waits_for_all_direct_workers_before_reporting_once() {
    use crate::host::requests::tests::recovery_tests::wait_for;

    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "lead", &root).await;
    harness.set_working("lead").await;
    for worker in ["w1", "w2"] {
        harness.add_child("lead", worker, &root).await;
        harness.set_working(worker).await;
    }
    harness.spawn_continuation_scheduler();
    let recovery = harness.recovery();
    let mut report = recovery.enter(&root).await.unwrap();
    assert_eq!(report.recovered.len(), 3);
    assert!(recovery::waiting_for_child_results(&harness.cfg, "lead").await);

    // 故意让中间层先取得启动资格，排除依赖 worker 已登记的假阳性。
    report.recovered = vec!["lead".into(), "w1".into()];
    recovery.launch(&report).await;
    wait_for("首个 worker 已向 lead 回报", || async {
        parent_notices(&harness, "lead").await.len() == 1
    })
    .await;
    assert!(recovery::waiting_for_child_results(&harness.cfg, "lead").await);
    assert_eq!(harness.recovery_rows("lead").await.len(), 1);
    assert_eq!(
        settled_meta(&harness, "lead").await.work_state,
        WorkState::Working
    );
    assert!(parent_notices(&harness, &root).await.is_empty());
    assert!(!child_streamed(&harness, "lead"));

    report.recovered = vec!["w2".into()];
    recovery.launch(&report).await;
    wait_for("末个 worker 唤醒 lead 后逐层回报", || async {
        !parent_notices(&harness, &root).await.is_empty()
    })
    .await;
    assert!(parent_notices(&harness, "lead").await.is_empty());
    assert!(harness.recovery_rows("lead").await.is_empty());
    assert!(child_streamed(&harness, "lead"));
    let notices = parent_notices(&harness, &root).await;
    assert_eq!(notices.len(), 1);
    assert!(super::reminder_body(&notices[0]).contains("child_thread_id: lead"));
    assert_eq!(
        settled_meta(&harness, "lead").await.agent_status,
        AgentStatus::Done
    );
}

#[tokio::test]
async fn recovered_lead_keeps_its_reminder_when_worker_needs_explicit_retry() {
    use crate::host::requests::tests::recovery_tests::wait_for;

    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "lead", &root).await;
    harness.add_child("lead", "worker", &root).await;
    harness.set_working("lead").await;
    harness.set_working("worker").await;
    harness.spawn_continuation_scheduler();
    let recovery = harness.recovery();
    let report = recovery.enter(&root).await.unwrap();
    let reminder = harness.recovery_rows("lead").await[0].id;
    let frozen = harness
        .sessions
        .lock()
        .await
        .get_mut("worker")
        .unwrap()
        .frozen
        .take();
    recovery.launch(&report).await;
    wait_for("worker 早失败后撤销运行登记", || async {
        harness
            .cfg
            .session_manager
            .get_session("worker")
            .is_some_and(|runtime| {
                runtime.recovery_launch_failed() && runtime.recovery_parent().is_none()
            })
            && !harness
                .cfg
                .session_manager
                .thread_has_runtime(&"worker".to_owned())
    })
    .await;
    assert!(parent_notices(&harness, &root).await.is_empty());
    assert_eq!(
        settled_meta(&harness, "lead").await.work_state,
        WorkState::Working
    );
    assert_eq!(harness.recovery_rows("lead").await[0].id, reminder);
    assert_eq!(harness.recovery_rows("worker").await.len(), 1);
    assert!(
        !crate::host::activation::mq_steering_allowed_checked(&harness.cfg, "worker")
            .await
            .unwrap()
    );
    assert!(!harness
        .cfg
        .session_manager
        .get_session("worker")
        .unwrap()
        .activation
        .user_stopped());

    harness
        .sessions
        .lock()
        .await
        .get_mut("worker")
        .unwrap()
        .frozen = frozen;
    let second = recovery.enter(&root).await.unwrap();
    assert!(
        second.recovered.iter().any(|thread| thread == "worker"),
        "{second:?}"
    );
    recovery.launch(&second).await;
    wait_for("补齐 worker 恢复后只回报一次", || async {
        !parent_notices(&harness, &root).await.is_empty()
    })
    .await;
    assert_eq!(parent_notices(&harness, &root).await.len(), 1);
    assert!(harness.recovery_rows("lead").await.is_empty());
    assert_eq!(
        settled_meta(&harness, "lead").await.agent_status,
        AgentStatus::Done
    );
}

#[tokio::test]
async fn recovered_lead_does_not_wait_for_a_redirected_worker() {
    let harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "lead", &root).await;
    harness.add_child("lead", "worker", &root).await;
    harness.set_working("lead").await;
    harness.set_working("worker").await;
    let recovery = harness.recovery();
    recovery.enter(&root).await.unwrap();
    assert!(recovery::waiting_for_child_results(&harness.cfg, "lead").await);
    set_completion_target(&harness, "worker", Some(&root)).await;
    assert!(!recovery::waiting_for_child_results(&harness.cfg, "lead").await);
}

async fn coordinator_harness(workspace: &tempfile::TempDir) -> RecoveryHarness {
    let mut harness = RecoveryHarness::durable(workspace.path()).await;
    let settings = workspace.path().join(".peri");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("settings.json"),
        r#"{"config":{"betas":{"coordinator-v1":true}}}"#,
    )
    .unwrap();
    let source = crate::provider::ConfigSource::load_at(
        workspace.path(),
        workspace.path().join("empty-global.json"),
    )
    .unwrap();
    let owner = Arc::get_mut(&mut harness.cfg).unwrap();
    owner.config_source = Arc::new(source);
    owner.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: workspace.path().to_string_lossy().into_owned(),
        bare: false,
        drive_cron_tick: false,
        mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
        capabilities: Default::default(),
    });
    harness.create_session().await;
    harness
}

#[tokio::test]
#[serial_test::serial]
#[ignore = "requires PERI_BOARD_BIN pointing to an MCP-capable vb binary"]
async fn coordinator_interrupt_keeps_board_but_close_drains_it_and_resume_rebinds() {
    let workspace = tempfile::tempdir().unwrap();
    let _home = crate::host::requests::tests::HomeDirGuard::set(workspace.path());
    let mut harness = coordinator_harness(&workspace).await;
    let id = harness.thread_id.clone();
    let request = serde_json::json!({"sessionId": id});
    {
        let mut states = harness.sessions.lock().await;
        let environment = states[&id].environment.clone().unwrap();
        let token = tokio_util::sync::CancellationToken::new();
        states.get_mut(&id).unwrap().cancel_token = Some(token.clone());
        let outcome = crate::host::notify::handle_notification(
            "session/cancel",
            &request,
            &mut states,
            &harness.cfg,
        )
        .await;
        assert!(token.is_cancelled());
        assert!(!states[&id].continuation_armed);
        assert!(outcome.continuation.is_none());
        crate::host::requests::tests::recovery_tests::wait_for(
            "Board consumer becomes ready after session start",
            || async { environment.board_consumer_ready() },
        )
        .await;
        assert!(environment.board_consumer_ready());
        states.get_mut(&id).unwrap().cancel_token = None;
        crate::host::requests::session_lifecycle::handle_close(&request, &harness.cfg, &mut states)
            .await
            .unwrap();
        assert!(!environment.board_consumer_ready());
        assert!(!states.contains_key(&id));
    }
    harness.load_session(&id).await;
    let environment = harness
        .sessions
        .lock()
        .await
        .get(&id)
        .and_then(|state| state.environment.clone())
        .expect("resumed session environment");
    crate::host::requests::tests::recovery_tests::wait_for(
        "resumed Board consumer becomes ready",
        || async { environment.board_consumer_ready() },
    )
    .await;
    let mut states = harness.sessions.lock().await;
    assert!(environment.board_consumer_ready());
    assert!(harness
        .cfg
        .session_manager
        .coordinator_mode_for(&id)
        .unwrap()
        .is_active());
    crate::host::requests::session_lifecycle::handle_close(&request, &harness.cfg, &mut states)
        .await
        .unwrap();
}

#[tokio::test]
#[serial_test::serial]
#[ignore = "requires PERI_BOARD_BIN pointing to an MCP-capable vb binary"]
async fn board_worker_is_never_recovered_as_a_regular_child_or_renamed_offline() {
    let workspace = tempfile::tempdir().unwrap();
    let _home = crate::host::requests::tests::HomeDirGuard::set(workspace.path());
    let harness = coordinator_harness(&workspace).await;
    let root = harness.thread_id.clone();
    let worker = "board-child".to_owned();
    harness.add_child(&root, &worker, &root).await;
    harness
        .cfg
        .session_resources
        .update_session_meta(
            &worker,
            &peri_acp_types::session_resources::SessionMetaPatch {
                title: Some(Some("workflow:board:claim:1".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // Even a worker with a valid completion target must not re-enter the
    // generic child loop after a crash. The Board decides whether to retry.
    harness.set_working(&worker).await;
    let report = harness.recovery().enter(&root).await.unwrap();
    assert!(report.recovered.is_empty() && report.failures.is_empty());
    assert!(harness.recovery_rows(&worker).await.is_empty());
    assert!(!harness.sessions.lock().await.contains_key(&worker));

    let rename = crate::host::session_title::rename(
        &serde_json::json!({"sessionId":worker,"title":"ordinary"}),
        &harness.cfg,
        &harness.transport,
        None,
    )
    .await;
    assert_eq!(rename.unwrap_err().code, -32010);
    for status in [AgentStatus::Active, AgentStatus::Done] {
        set_agent_status(&harness, &worker, status).await;
        let result = crate::host::requests::session_lifecycle::assemble_for_recovery(
            &harness.cfg,
            &harness.sessions,
            &worker,
        )
        .await;
        let err = result.unwrap_err();
        assert_eq!(err.code, -32010);
        assert!(err.message.contains("Board-managed"), "{err:?}");
        assert!(!harness.sessions.lock().await.contains_key(&worker));
    }
}

#[tokio::test]
#[serial_test::serial]
#[ignore = "requires PERI_BOARD_BIN pointing to an MCP-capable vb binary"]
async fn coordinator_hidden_child_recovery_cannot_grant_project_board_or_delegation() {
    use peri_acp_types::meta_harness::ChainSlot;

    let workspace = tempfile::tempdir().unwrap();
    let _home = crate::host::requests::tests::HomeDirGuard::set(workspace.path());
    let harness = coordinator_harness(&workspace).await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "lead", &root).await;
    harness.add_child("lead", "worker", &root).await;
    harness.set_working("worker").await;
    let recovery = harness.recovery();
    let report = recovery.enter(&root).await.unwrap();
    assert_eq!(report.recovered, vec!["worker".to_owned()]);

    let manager = &harness.cfg.session_manager;
    assert!(manager.coordinator_mode_for(&root).unwrap().is_active());
    assert!(!manager.coordinator_mode_for("worker").unwrap().is_active());
    let frozen = harness.sessions.lock().await["worker"]
        .frozen
        .clone()
        .unwrap();
    assert!(!crate::session::board_capability_enabled(&frozen));
    let disabled = &frozen.meta_harness().disabled_middlewares;
    assert!(!ChainSlot::Coordinator.enabled(disabled));
    assert!(!ChainSlot::SubAgent.enabled(disabled));
    assert!(!ChainSlot::AskUser.enabled(disabled));
    assert!(disabled.contains("workflow"));
    assert!(ChainSlot::Permission.enabled(disabled));
    let resources = &harness.cfg.session_resources;
    assert_eq!(
        resources.load_frozen_state(&root).await.unwrap(),
        resources
            .load_frozen_state(&"worker".to_owned())
            .await
            .unwrap(),
        "工作线程的持久快照必须继续与根会话逐字节相同"
    );
}

/// 3. 重复进入：提醒与 turn 都不成倍。
#[tokio::test]
async fn repeat_enter_keeps_one_reminder_and_one_turn() {
    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-b", &root).await;
    harness.set_working("child-b").await;
    harness.spawn_continuation_scheduler();
    let recovery = harness.recovery();

    let first = recovery.enter(&root).await.unwrap();
    assert_eq!(first.recovered, vec!["child-b".to_owned()]);
    let second = recovery.enter(&root).await.unwrap();
    assert!(second.recovered.is_empty(), "第二次进入不得再注入");
    assert_eq!(
        second.skipped,
        vec![
            peri_acp_types::recovery::RecoverySkip {
                thread_id: root.clone(),
                reason: RecoverySkipReason::Idle,
            },
            peri_acp_types::recovery::RecoverySkip {
                thread_id: "child-b".to_owned(),
                reason: RecoverySkipReason::AlreadyRunning,
            },
        ]
    );
    assert_eq!(harness.recovery_rows("child-b").await.len(), 1);

    recovery.launch(&first).await;
    crate::host::requests::tests::recovery_tests::wait_for("父 MQ 收到结果通知", || async {
        !parent_notices(&harness, &root).await.is_empty()
    })
    .await;
    harness._mock.assert_async().await;
    assert_eq!(parent_notices(&harness, &root).await.len(), 1);
}

/// 4. child 已有活实例（turn 正在跑）：复用，不重复注入也不启动第二个 turn。
#[tokio::test]
async fn live_child_instance_is_reused() {
    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-b", &root).await;
    harness.set_working("child-b").await;
    // `session/resume` 先装配 child，并把它标记为正在执行。
    harness.load_session("child-b").await;
    {
        let mut states = harness.sessions.lock().await;
        states.get_mut("child-b").unwrap().cancel_token =
            Some(tokio_util::sync::CancellationToken::new());
    }
    let recovery = harness.recovery();

    let report = recovery.enter(&root).await.unwrap();
    assert_eq!(report.reused, vec!["child-b".to_owned()]);
    assert!(report.recovered.is_empty());
    assert!(
        harness.recovery_rows("child-b").await.is_empty(),
        "已有实例不注入"
    );
}

/// 5. child 在准备期间被 Stop：不启动，提醒留在它自己的 MQ。
#[tokio::test]
async fn stop_during_preparation_never_launches_the_child() {
    let mut harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-b", &root).await;
    harness.set_working("child-b").await;
    harness.spawn_continuation_scheduler();
    let recovery = harness.recovery();

    let report = recovery.enter(&root).await.unwrap();
    assert_eq!(report.recovered, vec!["child-b".to_owned()]);
    // 准备完成、启动前：用户 Stop 了该 child（Stop 同时提交停止意图）。
    harness
        .cfg
        .session_manager
        .get_session("child-b")
        .expect("child 运行时必须已装配")
        .activation
        .suppress();
    harness
        .cfg
        .session_resources
        .set_work_state(&"child-b".to_owned(), WorkState::Stopped)
        .await
        .unwrap();

    recovery.launch(&report).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!harness._mock.matched(), "Stop 之后不得启动 turn");
    assert_eq!(harness.recovery_rows("child-b").await.len(), 1, "提醒保留");
    assert!(
        parent_notices(&harness, &root).await.is_empty(),
        "没有 turn 就没有结果通知"
    );
}

/// 6. child 装配失败：请求仍成功，报告里是 Skip，数据与工作意图原样保留。
#[tokio::test]
async fn child_assembly_failure_is_reported_as_skip_without_failing_the_entry() {
    let harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-b", &root).await;
    harness.set_working("child-b").await;
    // 执行目录不可用：`session/resume` 同款准入会拒绝该 child（WorkspaceUnavailable）。
    set_cwd(
        &harness.db_path,
        "child-b",
        "/nonexistent/peri/recovery-child",
    )
    .await;
    let recovery = harness.recovery();

    let report = recovery
        .enter(&root)
        .await
        .expect("child 装配失败不得失败请求");
    assert!(report.recovered.is_empty());
    assert!(
        report.failures.is_empty(),
        "装配失败按 Skip 报告：{report:?}"
    );
    assert_eq!(
        report.skipped,
        vec![
            peri_acp_types::recovery::RecoverySkip {
                thread_id: root.clone(),
                reason: RecoverySkipReason::Idle,
            },
            peri_acp_types::recovery::RecoverySkip {
                thread_id: "child-b".to_owned(),
                reason: RecoverySkipReason::AssemblyFailed,
            },
        ]
    );
    assert!(!harness._mock.matched());
    assert!(
        harness.recovery_rows("child-b").await.is_empty(),
        "装配失败不得注入提醒"
    );
    assert_eq!(
        harness
            .cfg
            .session_resources
            .load_session_meta(&"child-b".to_owned())
            .await
            .unwrap()
            .work_state,
        WorkState::Working,
        "失败不得改写工作意图"
    );
}

/// 121 个 active+working、缺投递目标的 child：逐项失败，但零装配、零 manager 残留。
#[tokio::test]
async fn missing_target_children_fail_without_assembling_or_leaking_sessions() {
    const CHILDREN: usize = 121;
    let harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    for index in 0..CHILDREN {
        let child = format!("missing-{index:03}");
        harness.add_child(&root, &child, &root).await;
        harness.set_working(&child).await;
        set_completion_target(&harness, &child, None).await;
    }
    let recovery = harness.recovery();

    let report = recovery.enter(&root).await.expect("缺目标只记逐项失败");
    assert_eq!(report.failures.len(), CHILDREN, "{report:?}");
    assert!(
        report.failures.iter().all(|failure| failure
            .detail
            .contains("child completion target is unavailable")),
        "{report:?}"
    );
    assert!(report.recovered.is_empty(), "{report:?}");

    let states = harness.sessions.lock().await;
    assert_eq!(states.len(), 1, "缺目标的 child 不得发布运行实例");
    assert!(
        states.contains_key(&root),
        "{:?}",
        states.keys().collect::<Vec<_>>()
    );
    drop(states);
    for index in 0..CHILDREN {
        let child = format!("missing-{index:03}");
        assert!(
            harness.cfg.session_manager.get_session(&child).is_none(),
            "{child} 不得登记 manager"
        );
        assert!(
            harness
                .cfg
                .session_manager
                .session_id_for_thread(&ThreadId::from(child.clone()))
                .is_none(),
            "{child} 不得登记 thread 映射"
        );
    }
    assert!(!harness._mock.matched(), "准备阶段不得调用模型");
}

/// 投递目标越界：记录失败但不装配。
#[tokio::test]
async fn target_outside_the_root_tree_fails_without_assembly() {
    let harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-b", &root).await;
    harness.set_working("child-b").await;
    set_completion_target(&harness, "child-b", Some("ghost-thread")).await;
    let recovery = harness.recovery();

    let report = recovery.enter(&root).await.expect("目标越界只记逐项失败");
    let failure = report
        .failures
        .iter()
        .find(|failure| failure.thread_id == "child-b")
        .expect("越界目标必须记为失败");
    assert!(
        failure.detail.contains("outside the root tree"),
        "{}",
        failure.detail
    );
    assert!(harness.sessions.lock().await.get("child-b").is_none());
    assert!(harness.cfg.session_manager.get_session("child-b").is_none());
    assert!(harness.recovery_rows("child-b").await.is_empty());
}

/// 装配期间投递目标变化：装配后复核失败，回收本次发布的实例。
#[tokio::test]
async fn target_change_during_assembly_rolls_back_the_assembled_child() {
    let harness = RecoveryHarness::new().await;
    let root = harness.thread_id.clone();
    harness.add_child(&root, "child-change", &root).await;
    harness.add_child(&root, "child-b", &root).await;
    harness.set_working("child-change").await;
    let gate = admission_gate::install(
        "child-change",
        admission_gate::PausePoint::AfterColdAssembly,
    );
    let recovery = harness.recovery();
    let entered = root.clone();
    let task = tokio::spawn(async move { recovery.enter(&entered).await });

    gate.wait_arrived(1).await;
    assert!(
        harness.sessions.lock().await.get("child-change").is_some(),
        "装配后复核前应先发布运行实例"
    );
    set_completion_target(&harness, "child-change", Some("child-b")).await;
    gate.release(1);
    let report = task.await.unwrap().expect("装配期间目标变化只记逐项失败");
    admission_gate::uninstall(
        "child-change",
        admission_gate::PausePoint::AfterColdAssembly,
    );

    let failure = report
        .failures
        .iter()
        .find(|failure| failure.thread_id == "child-change")
        .expect("装配期间目标变化必须记为失败");
    assert!(
        failure.detail.contains("changed during recovery"),
        "{}",
        failure.detail
    );
    assert!(
        harness.sessions.lock().await.get("child-change").is_none(),
        "最终失败必须回收本次装配"
    );
    assert!(
        harness
            .cfg
            .session_manager
            .get_session("child-change")
            .is_none(),
        "不得残留 manager 登记"
    );
    assert!(harness.recovery_rows("child-change").await.is_empty());
}

include!("recovery_child_test_part2_test.rs");

#[path = "board_consumer/stdio_test.rs"]
mod board_stdio_tests;
