//! 异常退出与再进入的提交边界（设计 §9「MQ 已移交／进程退出」一行、§10 阶段 5）。
//!
//! 夹具仍然只用临时库，但每个「进程」是**独立门面 + 独立 `SessionManager`**：它们
//! 之间只共享那个 SQLite 文件。这样断言的是「已提交内容可见、未提交内容不可见」，
//! 而不是同一连接内的内存状态。
//!
//! 真实进程边界（`peri acp` 子进程）由 `peri-tui/tests/session_recovery_process.rs`
//! 覆盖；本文件证明的是同一库文件上存储与恢复语义的正确性。

use crate::host::requests::tests::recovery_tests::RecoveryHarness;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::recovery::SessionRecovery;
use peri_acp_types::recovery::{RecoverySkip, RecoverySkipReason};
use peri_acp_types::session::{MessageKind, MessageSource, QueuedMessage};

use sqlx::Connection as _;
use std::time::Duration;

/// 1. 已提交的 `working` + 已提交的 MQ 行 → 新进程进入时恰好一条提醒、恰好一个 turn。
///
/// 待发行取被动 Kind（`Info`）：它跨进程可见但不授予执行资格，本轮由恢复提醒驱动；
/// 提醒是**追加**一条，不顶替已有待发内容。
#[tokio::test]
async fn committed_working_and_queue_recover_once_in_a_new_host() {
    let workspace = tempfile::tempdir().unwrap();
    let mut exited = RecoveryHarness::durable(workspace.path()).await;
    exited.create_session().await;
    let thread_id = exited.thread_id.clone();
    exited.set_working(&thread_id).await;
    exited
        .queue(&thread_id)
        .enqueue(QueuedMessage::new(
            MessageKind::Info,
            MessageSource::SystemInjected,
            BaseMessage::human("继续"),
        ))
        .await
        .unwrap();
    // 退出前未收尾：不给 Stop、不写 idle、不移交 MQ。池随进程消失，只剩已提交事实。
    drop(exited);

    let mut host = RecoveryHarness::durable(workspace.path()).await;
    host.load_session(&thread_id).await;
    host.spawn_continuation_scheduler();

    let queued = host
        .queue(&thread_id)
        .query(peri_acp_types::session::MqFilter::default())
        .await
        .unwrap();
    assert_eq!(queued.len(), 1, "已提交的待发行必须在新进程可见");

    let recovery = host.recovery();
    let report = recovery.enter(&thread_id).await.expect("恢复准备必须成功");
    assert_eq!(report.recovered, vec![thread_id.clone()]);
    assert_eq!(
        host.recovery_rows(&thread_id).await.len(),
        1,
        "只允许一条恢复提醒"
    );
    assert_eq!(
        host.queue(&thread_id)
            .query(peri_acp_types::session::MqFilter::default())
            .await
            .unwrap()
            .len(),
        2,
        "提醒追加在待发行之后，不能顶替它们"
    );

    recovery.launch(&report).await;
    crate::host::requests::tests::recovery_tests::wait_for("恢复 turn 调用模型", || async {
        host._mock.matched()
    })
    .await;
    host._mock.assert_async().await;
}

/// 1b. 已提交的 `working` + 用户待发行：进入后的恢复提醒不得被失败水位压掉。
///
/// 场景：进入时队列里已有一条 `ensure_processing` 的用户待发输入；`enter` 注入提醒后，
/// 一次在 Receive 之前就失败的尝试把失败水位推到了提醒之后。`launch` 的 continuation
/// 仍须发起模型请求并移交提醒。旧进程未移交的用户输入保留原 ID，等待用户重选。
#[tokio::test]
async fn recovery_reminder_survives_an_earlier_failed_attempt() {
    let workspace = tempfile::tempdir().unwrap();
    let mut exited = RecoveryHarness::durable(workspace.path()).await;
    exited.create_session().await;
    let thread_id = exited.thread_id.clone();
    exited.set_working(&thread_id).await;
    let pending = exited
        .queue(&thread_id)
        .enqueue(QueuedMessage::prompt(
            MessageSource::UserInput,
            BaseMessage::human("crash me after enqueue"),
        ))
        .await
        .unwrap();
    drop(exited);

    let mut host = RecoveryHarness::durable(workspace.path()).await;
    host.load_session(&thread_id).await;
    host.spawn_continuation_scheduler();

    let recovery = host.recovery();
    let report = recovery.enter(&thread_id).await.expect("恢复准备必须成功");
    assert_eq!(report.recovered, vec![thread_id.clone()]);
    assert_eq!(
        host.recovery_rows(&thread_id).await.len(),
        1,
        "进入只注入一条提醒"
    );
    // 失败水位是「该次尝试开始时的 MQ 水位」：一个在 Receive 之前失败的尝试
    // （例如 attach 被并发预留拒绝）会把刚注入的提醒也算作已尝试。
    let inputs = host.queue(&thread_id).activation_ids().await.unwrap();
    assert!(!inputs.is_empty(), "提醒必须在队列中");
    {
        let runtime = host.cfg.session_manager.get_session(&thread_id).unwrap();
        runtime.activation.admit(inputs.into());
        runtime.activation.record_failed_attempt();
    }

    recovery.launch(&report).await;

    crate::host::requests::tests::recovery_tests::wait_for(
        "恢复 turn 调用模型且提醒被移交",
        || async {
            let model_turn = host
                .recorded
                .notifications()
                .iter()
                .any(|(method, params)| {
                    method == "session/update"
                        && params["update"]["sessionUpdate"] == "agent_message_chunk"
                });
            model_turn && host.recovery_rows(&thread_id).await.is_empty()
        },
    )
    .await;
    host._mock.assert_async().await;
    let queue = host.queue(&thread_id);
    let drafts = queue
        .query(peri_acp_types::session::MqFilter {
            user_input_only: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(drafts.len(), 1, "恢复提醒不得带走旧进程的用户待发输入");
    assert_eq!(drafts[0].id, pending.entry.id);
    assert!(!queue.history_contains(pending.entry.id).await.unwrap());
    assert!(
        !host
            .recorded
            .notifications()
            .iter()
            .any(|(method, params)| {
                method == "peri/agent_event" && params["event"]["type"] == "user_input_delivered"
            }),
        "保留的草稿不能产生交付回执"
    );
    assert!(
        host.recovery_rows(&thread_id).await.is_empty(),
        "失败水位不得让恢复重复注入提醒"
    );
}

/// 2. 未提交的 `working` 不可见：进入既不恢复，也不落任何提醒；提交后才恢复。
///
/// 用同库上的第二个连接持有写事务来模拟「崩溃前未提交」：只要事务没提交，
/// 恢复读取到的仍是 `idle`。回滚与提交各验一次。
#[tokio::test]
async fn uncommitted_working_is_invisible_until_the_transaction_commits() {
    let harness = RecoveryHarness::new().await;
    let thread_id = harness.thread_id.clone();
    let recovery = harness.recovery();
    let mut writer = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&harness.db_path),
    )
    .await
    .unwrap();

    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut writer)
        .await
        .unwrap();
    sqlx::query("UPDATE threads SET work_state = 'working' WHERE id = ?1")
        .bind(&thread_id)
        .execute(&mut writer)
        .await
        .unwrap();

    let pending = recovery.enter(&thread_id).await.expect("未提交不是错误");
    assert!(
        pending.recovered.is_empty(),
        "未提交的工作意图不得授权恢复：{pending:?}"
    );
    assert_eq!(
        pending.skipped,
        vec![RecoverySkip {
            thread_id: thread_id.clone(),
            reason: RecoverySkipReason::Idle,
        }]
    );
    assert!(
        harness.recovery_rows(&thread_id).await.is_empty(),
        "不恢复就更不得注入提醒"
    );
    assert!(!harness._mock.matched(), "未提交不得启动 turn");

    sqlx::query("ROLLBACK").execute(&mut writer).await.unwrap();
    let rolled_back = recovery.enter(&thread_id).await.unwrap();
    assert!(
        rolled_back.recovered.is_empty(),
        "回滚后仍未工作：{rolled_back:?}"
    );

    // 同一意图真正提交之后，新进入必须恢复。
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut writer)
        .await
        .unwrap();
    sqlx::query("UPDATE threads SET work_state = 'working' WHERE id = ?1")
        .bind(&thread_id)
        .execute(&mut writer)
        .await
        .unwrap();
    sqlx::query("COMMIT").execute(&mut writer).await.unwrap();
    writer.close().await.unwrap();

    let committed = recovery.enter(&thread_id).await.unwrap();
    assert_eq!(committed.recovered, vec![thread_id.clone()]);
    assert_eq!(harness.recovery_rows(&thread_id).await.len(), 1);
}

/// 3. 同一根跨「进程」重复进入：恢复 turn 只发生一次，提醒不会二次注入。
///
/// 第一次进入完成一个 turn；随后新进程再次 load 同一个 thread，必须零注入、零 turn。
#[tokio::test]
async fn reentry_in_a_third_host_does_not_repeat_the_recovered_turn() {
    let workspace = tempfile::tempdir().unwrap();
    let mut exited = RecoveryHarness::durable(workspace.path()).await;
    exited.create_session().await;
    let thread_id = exited.thread_id.clone();
    exited.set_working(&thread_id).await;
    drop(exited);

    let mut first = RecoveryHarness::durable(workspace.path()).await;
    first.load_session(&thread_id).await;
    first.spawn_continuation_scheduler();
    let recovery = first.recovery();
    let report = recovery.enter(&thread_id).await.unwrap();
    assert_eq!(report.recovered, vec![thread_id.clone()]);
    recovery.launch(&report).await;
    crate::host::requests::tests::recovery_tests::wait_for("恢复 turn 调用模型", || async {
        first._mock.matched()
    })
    .await;
    first._mock.assert_async().await;
    crate::host::requests::tests::recovery_tests::wait_for("提醒被 Receive 移交", || async {
        first.recovery_rows(&thread_id).await.is_empty()
    })
    .await;
    drop(first);

    let mut again = RecoveryHarness::durable(workspace.path()).await;
    again.load_session(&thread_id).await;
    let second = again.recovery().enter(&thread_id).await.unwrap();
    assert!(
        second.recovered.is_empty(),
        "重复进入不得再注入提醒：{second:?}"
    );
    assert!(again.recovery_rows(&thread_id).await.is_empty());
    // 没有 continuation 消费者时也就没有 turn；给调度留出窗口再确认模型未被调用。
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!again._mock.matched(), "重复进入不得启动第二个 turn");
}

/// Stop 落库后放行已经获准的续跑。它尝试写工作意图后，在任何撤回、模型调用或
/// 收尾前杀掉整个进程，让新宿主只根据 SQLite 判断是否还有资格恢复。
#[tokio::test]
async fn durable_stop_survives_late_continuation_and_process_death() {
    use peri_acp_types::thread::WorkState;
    const ROOT: &str = "PERI_TEST_DURABLE_STOP_CHILD";
    const READY: &str = "intent-checked";

    if let Some(root) = std::env::var_os(ROOT) {
        use crate::host::prompt_dispatch::admission_gate;
        let root = std::path::PathBuf::from(root);
        let mut host = RecoveryHarness::durable(&root).await;
        host.create_session().await;
        let id = host.thread_id.clone();
        host.set_working(&id).await;
        host.spawn_continuation_scheduler();
        let recovery = host.recovery();
        let report = recovery.enter(&id).await.unwrap();
        assert_eq!(report.recovered, vec![id.clone()]);
        let before = admission_gate::install(&format!("{id}:before_work_intent"));
        let after = admission_gate::install(&format!("{id}:after_work_intent"));
        recovery.launch(&report).await;
        tokio::time::timeout(super::WAIT_TIMEOUT, before.entered.notified())
            .await
            .expect("续跑未到达工作意图写入前");
        let outcome = {
            let mut states = host.sessions.lock().await;
            assert!(states[&id].continuation_in_flight);
            crate::host::notify::handle_notification(
                "session/cancel",
                &serde_json::json!({"sessionId": id}),
                &mut states,
                &host.cfg,
            )
            .await
        };
        crate::host::notify::persist_notification_effects(
            "session/cancel",
            &host.cfg,
            outcome.stop_targets,
            outcome.context_usage_invalidations,
        )
        .await;
        let resources = &host.cfg.session_resources;
        assert_eq!(
            resources.load_session_meta(&id).await.unwrap().work_state,
            WorkState::Stopped
        );
        before.release.notify_one();
        tokio::time::timeout(super::WAIT_TIMEOUT, after.entered.notified())
            .await
            .expect("续跑未到达工作意图写入后");
        assert!(!host._mock.matched());
        assert_eq!(host.recovery_rows(&id).await.len(), 1);
        std::fs::write(root.join("ready.tmp"), &id).unwrap();
        std::fs::rename(root.join("ready.tmp"), root.join(READY)).unwrap();
        tokio::time::sleep(super::WAIT_TIMEOUT).await;
        panic!("父进程没有在收尾前中断续跑");
    }

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::durable_stop_survives_late_continuation_and_process_death");
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(ROOT, root)
        .env("TMPDIR", root)
        .env("TEMP", root)
        .env("TMP", root)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(super::WAIT_TIMEOUT, async {
        while !root.join(READY).exists() {
            assert!(child.try_wait().unwrap().is_none(), "子进程提前退出");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("续跑没有到达写入后暂停点");
    child.kill().await.unwrap();
    let status = child.wait().await.unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(9)
    );

    let id = std::fs::read_to_string(root.join(READY)).unwrap();
    let mut cold = RecoveryHarness::durable(root).await;
    let state = cold
        .cfg
        .session_resources
        .load_session_meta(&id)
        .await
        .unwrap()
        .work_state;
    cold.load_session(&id).await;
    let report = cold.recovery().enter(&id).await.unwrap();
    assert!(
        state == WorkState::Stopped && report.recovered.is_empty(),
        "Stop committed, cold work_state={state:?}, recovered={}, report={report:?}",
        report.recovered.len()
    );
    assert!(report.failures.is_empty());
    assert_eq!(cold.recovery_rows(&id).await.len(), 1, "停止不撤销待发提醒");
}

/// 准备完成后另一宿主先取得执行权。已发出的恢复请求必须重查互斥，
/// 并让下次显式进入能重用原提醒，不能被本机 Launched 占位永久挡住。
#[tokio::test]
async fn busy_after_prepare_allows_explicit_reentry_with_the_same_reminder() {
    use crate::host::{continuation, dispatch_lock, dispatch_prompt_turn, PromptOrigin};

    let mut host = RecoveryHarness::new().await;
    let id = host.thread_id.clone();
    host.set_working(&id).await;
    let recovery = host.recovery();
    let first = recovery.enter(&id).await.unwrap();
    assert_eq!(first.recovered, vec![id.clone()]);
    let original = host.recovery_rows(&id).await;
    assert_eq!(original.len(), 1);

    let other = super::open_facade(&host.db_path).await;
    let held = dispatch_lock::acquire(other.as_ref(), &id)
        .await
        .unwrap()
        .expect("准备完成必须释放锁");
    assert!(held.is_local());
    recovery.launch(&first).await;
    assert!(recovery.has_launched_admission(&id));

    // 第一次手动接住启动门实际发出的请求，以观察调度器通常只记录到日志的错误。
    // listener 也可能发出普通唤醒，不能用它替代带 recovery 标记的请求。
    let request = loop {
        let request = host
            .receiver
            .as_mut()
            .unwrap()
            .try_recv()
            .expect("缺少恢复请求");
        if request.recovery {
            break request;
        }
    };
    assert_eq!(request.session_id, id);
    let epoch = continuation::take_continuation_for_request(
        host.sessions.lock().await.get_mut(&id).unwrap(),
        &request,
    )
    .expect("首次恢复应获得调度资格");
    let error = tokio::time::timeout(
        super::WAIT_TIMEOUT,
        dispatch_prompt_turn(
            serde_json::json!({"sessionId": id, "message": {"role": "user", "content": []}}),
            PromptOrigin::Continuation {
                recovery: request.recovery,
            },
            Some(epoch),
            &host.sessions,
            &host.locks,
            &host.transport,
            &host.cfg,
            &host.sender,
        ),
    )
    .await
    .expect("锁忙不得等持有者退出")
    .expect_err("准备阶段的资格不能绕过派发互斥");
    assert_eq!(error.code, -32020);
    assert_eq!(error.data.unwrap()["reason"], "session_busy");
    assert!(!host._mock.matched());
    {
        let states = host.sessions.lock().await;
        assert!(!states[&id].continuation_in_flight && states[&id].cancel_token.is_none());
    }
    let pending = host.recovery_rows(&id).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].watermark(), original[0].watermark());
    assert!(host
        .cfg
        .session_manager
        .get_session(&id)
        .unwrap()
        .recovery_launch_failed());

    drop(held);
    let retry = recovery.enter(&id).await.unwrap();
    assert_eq!(retry.recovered, vec![id.clone()]);
    let adopted = host.recovery_rows(&id).await;
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].watermark(), original[0].watermark());
    recovery.launch(&retry).await;
    assert!(recovery.has_launched_admission(&id));
    host.spawn_continuation_scheduler();
    super::wait_for("重进后仅执行一次并移交原提醒", || async {
        host._mock.matched()
            && host.recovery_rows(&id).await.is_empty()
            && !host.sessions.lock().await[&id].continuation_in_flight
    })
    .await;
    assert_eq!(
        other.load_session_meta(&id).await.unwrap().work_state,
        super::WorkState::Idle
    );
    host._mock.assert_async().await;
}
