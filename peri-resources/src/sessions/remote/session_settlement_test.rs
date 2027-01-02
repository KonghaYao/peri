use super::{
    AgentStatus, FaultPlan, Fixture, MessageId, MessagePolicy, MqEnqueueDisposition,
    PersistedPayload, SessionResourceErrorKind, ThreadId, WorkState,
};
use crate::sessions::data::SessionDataPort;

// ─── 入队与结算的批内原子性 ────────────────────────────────────────────────────

/// 让夹具回到「child 尚未结算」的状态，用于在同一 child 上制造重复/竞态结算。
async fn reset_child_active(fixture: &Fixture, child: &ThreadId) {
    sqlx::query("UPDATE threads SET agent_status = 'active', work_state = 'working' WHERE id = $1")
        .bind(child.as_str())
        .execute(&fixture.pool)
        .await
        .unwrap();
}

/// 插入与提升同批：只让提升语句失败时，插入也必须一起回滚，不能留下 `idle + pending`。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_enqueue_inserted_promotes_in_the_same_batch() {
    let fixture = super::fixture().await;
    let thread = super::thread("mq-thread");
    fixture
        .data
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_work_promote BEFORE UPDATE ON threads
         FOR EACH ROW WHEN (NEW.work_state = 'working') EXECUTE FUNCTION pg_temp.reject_fixture_write()",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();

    let error = fixture
        .data
        .mq_enqueue(&thread, super::input(MessageId::new(), "wake"))
        .await
        .unwrap_err();
    // 触发器中止的 SDK 分类随驱动而定：这里只要求「确定未生效」，语义由回滚断言覆盖。
    assert!(
        matches!(
            error.kind(),
            SessionResourceErrorKind::InvalidInput { .. }
                | SessionResourceErrorKind::Unavailable { .. }
        ),
        "{error:?}"
    );
    assert_eq!(
        super::mq_rows(&fixture, &thread).await,
        0,
        "插入必须随提升失败一起回滚"
    );
    assert_eq!(super::work_state(&fixture, &thread).await, WorkState::Idle);
}

/// 整批在发出前丢失：不返回已接纳，也不留下任何行。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_enqueue_dropped_batch_is_not_accepted() {
    let fixture = super::fixture().await;
    let thread = super::thread("mq-thread");
    fixture
        .data
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();
    fixture
        .data
        .inject_faults(FaultPlan {
            drop_before_send: Some("mq_enqueue".to_owned()),
            ..Default::default()
        })
        .await;

    let error = fixture
        .data
        .mq_enqueue(&thread, super::input(MessageId::new(), "wake"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.kind(),
            SessionResourceErrorKind::PersistenceUncertain { .. }
        ),
        "{error:?}"
    );
    assert_eq!(super::mq_rows(&fixture, &thread).await, 0);
    assert_eq!(super::work_state(&fixture, &thread).await, WorkState::Idle);
}

/// 既有事实不能让 Stop 失效，首次接纳的 B 不受迟到的旧 Stop 影响。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_work_is_scoped_to_the_admitted_input() {
    let fixture = super::fixture().await;
    let thread = super::thread("mq-thread");
    let id = MessageId::new();
    let store = &fixture.data;
    store
        .mq_enqueue(&thread, super::input(id, "A"))
        .await
        .unwrap();
    store.stop_work_for_inputs(&thread, &[id]).await.unwrap();
    let replay = store
        .mq_enqueue(&thread, super::input(id, "A"))
        .await
        .unwrap();
    assert_eq!(replay.disposition, MqEnqueueDisposition::Existing);
    assert_eq!(
        super::work_state(&fixture, &thread).await,
        WorkState::Stopped
    );
    store
        .mq_enqueue(&thread, super::input(MessageId::new(), "B"))
        .await
        .unwrap();
    store.stop_work_for_inputs(&thread, &[id]).await.unwrap();
    assert_eq!(
        super::work_state(&fixture, &thread).await,
        WorkState::Working
    );
}

/// 结算批在发出前丢失：终态、意图与结果都不落库。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_is_single_batch_before_send() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");
    fixture
        .data
        .set_work_state(&child, WorkState::Working)
        .await
        .unwrap();
    fixture
        .data
        .inject_faults(FaultPlan {
            drop_before_send: Some("finalize_child_terminal".to_owned()),
            ..Default::default()
        })
        .await;

    let error = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(MessageId::new(), "child done"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.kind(),
            SessionResourceErrorKind::PersistenceUncertain { .. }
        ),
        "{error:?}"
    );
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("active".to_owned(), "working".to_owned())
    );
    assert_eq!(super::mq_rows(&fixture, &target).await, 0);
}

/// 结果插入失败时终态与工作意图必须一起回滚：不能留下「终态已写、结果未入队」。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_rolls_back_when_the_result_insert_fails() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");
    let id = MessageId::new();
    fixture
        .data
        .set_work_state(&child, WorkState::Working)
        .await
        .unwrap();
    // 语句文本只由本测试的固定前缀与 UUID 组成，不含外部输入。
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER fail_result_insert BEFORE INSERT ON thread_mq
         FOR EACH ROW WHEN (NEW.id = '{}') EXECUTE FUNCTION pg_temp.reject_fixture_write()",
        id.as_uuid()
    )))
    .execute(&fixture.pool)
    .await
    .unwrap();

    fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(id, "child done"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("active".to_owned(), "working".to_owned()),
        "终态与工作意图不得越过失败的批次"
    );
    assert_eq!(super::mq_rows(&fixture, &target).await, 0);
    assert_eq!(super::history_rows(&fixture, &target).await, 0);
}

/// 批次已提交但响应丢失：返回未决；同一 ID 重试读到已落地事实，不重复写结果。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_unknown_reply_is_retryable() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");
    let id = MessageId::new();
    fixture
        .data
        .set_work_state(&child, WorkState::Working)
        .await
        .unwrap();
    fixture
        .data
        .inject_faults(FaultPlan {
            drop_reply: Some("finalize_child_terminal".to_owned()),
            ..Default::default()
        })
        .await;

    let error = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(id, "child done"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.kind(),
            SessionResourceErrorKind::PersistenceUncertain { .. }
        ),
        "{error:?}"
    );

    let retry = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(id, "child done"),
        )
        .await
        .unwrap();
    assert_eq!(retry.disposition, MqEnqueueDisposition::Existing);
    assert_eq!(
        super::mq_rows(&fixture, &target).await,
        1,
        "不得重复接纳结果"
    );
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("done".to_owned(), "idle".to_owned())
    );
}

/// 结算维护接收方工作意图：新到独立结果可在 Stop 后重新取得资格，passive 不提升。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_maintains_receiver_work_intent() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");

    fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(MessageId::new(), "ensure"),
        )
        .await
        .unwrap();
    assert_eq!(
        super::work_state(&fixture, &target).await,
        WorkState::Working
    );

    fixture
        .data
        .set_work_state(&target, WorkState::Idle)
        .await
        .unwrap();
    reset_child_active(&fixture, &child).await;
    let mut passive = super::terminal_input(MessageId::new(), "passive");
    passive.policy = MessagePolicy::passive();
    fixture
        .data
        .finalize_child_terminal(&child, AgentStatus::Done, WorkState::Idle, &target, passive)
        .await
        .unwrap();
    assert_eq!(super::work_state(&fixture, &target).await, WorkState::Idle);

    fixture
        .data
        .set_work_state(&target, WorkState::Stopped)
        .await
        .unwrap();
    reset_child_active(&fixture, &child).await;
    fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(MessageId::new(), "fresh delivery after stop"),
        )
        .await
        .unwrap();
    assert_eq!(
        super::work_state(&fixture, &target).await,
        WorkState::Working
    );
}

/// 目标已终态：结果行就绪、child 仍 `active` 也不得把 target 从终态 + `idle` 提升为
/// `working`。结果本身仍按 MQ 规则接纳，改变的只有接收方工作意图。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_does_not_promote_a_terminal_receiver() {
    for terminal in [
        AgentStatus::Error,
        AgentStatus::Done,
        AgentStatus::Cancelled,
    ] {
        let fixture = super::fixture().await;
        let child = super::thread("other-thread");
        let target = super::thread("mq-thread");
        // 终态 target 的 `work_state` 是派生值；旧路径可能停在 `idle`。
        sqlx::query("UPDATE threads SET agent_status = $1, work_state = 'idle' WHERE id = $2")
            .bind(terminal.as_str())
            .bind(target.as_str())
            .execute(&fixture.pool)
            .await
            .unwrap();

        let outcome = fixture
            .data
            .finalize_child_terminal(
                &child,
                AgentStatus::Done,
                WorkState::Idle,
                &target,
                super::terminal_input(MessageId::new(), "result to terminal parent"),
            )
            .await
            .unwrap();
        assert_eq!(outcome.disposition, MqEnqueueDisposition::Inserted);
        assert_eq!(
            super::terminal_facts(&fixture, &target).await,
            (terminal.as_str().to_owned(), "idle".to_owned()),
            "{terminal:?}: 终态 target 的 agent_status 与 work_state 都不得改变"
        );
        assert_eq!(
            super::terminal_facts(&fixture, &child).await,
            ("done".to_owned(), "idle".to_owned()),
            "{terminal:?}: child 仍按本次结算写入终态"
        );
        assert_eq!(
            super::mq_rows(&fixture, &target).await,
            1,
            "结果仍要落在目标 MQ"
        );
    }
}

/// 终态只写一次：同一 child 先 Done 再 Error（不同结果 ID）。后到的结算既不能覆盖终态，
/// 也不能再投递一条结果；结果未落地时按批后读取归类为冲突。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_later_terminal_does_not_overwrite_the_first() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");
    fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(MessageId::new(), "child done"),
        )
        .await
        .unwrap();
    fixture
        .data
        .set_work_state(&target, WorkState::Idle)
        .await
        .unwrap();

    let late = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Error,
            WorkState::Working,
            &target,
            super::terminal_input(MessageId::new(), "child failed"),
        )
        .await
        .expect("已终态 child 的迟到结算成功 no-op");
    assert_eq!(late.disposition, MqEnqueueDisposition::Existing);
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("done".to_owned(), "idle".to_owned()),
        "后到的 Error 不得覆盖已提交的 Done"
    );
    assert_eq!(
        super::mq_rows(&fixture, &target).await,
        1,
        "父 MQ 只能有一条结果"
    );
    assert_eq!(
        super::work_state(&fixture, &target).await,
        WorkState::Idle,
        "后到的结算不得提升接收方意图"
    );
}

/// 批前读到 `active`、批间另一个结算提交：本批的结果插入与终态更新都因守卫失效，
/// 批后按读取归类为 `Existing`；终态与结果行都只保留先提交的那一份。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_does_not_overwrite_a_settlement_committed_after_the_read() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");
    let id = MessageId::new();
    fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(id, "child done"),
        )
        .await
        .unwrap();
    // 把夹具恢复到「先提交的结算尚未发生」：批前读取因此看到 active/working。
    reset_child_active(&fixture, &child).await;
    fixture
        .data
        .set_work_state(&target, WorkState::Idle)
        .await
        .unwrap();
    // 批前读取之后、本批提交之前，另一个结算落下同一 child 的终态。
    *fixture.transport.before_batch.lock().unwrap() = Some(format!(
        "UPDATE threads SET agent_status = 'done', work_state = 'idle' WHERE id = '{}'",
        child.as_str()
    ));

    let replay = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Error,
            WorkState::Working,
            &target,
            super::terminal_input(id, "child done"),
        )
        .await
        .unwrap();
    assert_eq!(replay.disposition, MqEnqueueDisposition::Existing);
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("done".to_owned(), "idle".to_owned()),
        "批间提交的终态不得被后到批次覆盖"
    );
    assert_eq!(
        super::mq_rows(&fixture, &target).await,
        1,
        "不得重复接纳结果"
    );
    assert_eq!(super::work_state(&fixture, &target).await, WorkState::Idle);
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_retried_result_cannot_terminate_a_resumed_child() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");
    let message = super::terminal_input(MessageId::new(), "original result");
    for expected in [
        MqEnqueueDisposition::Inserted,
        MqEnqueueDisposition::Existing,
        MqEnqueueDisposition::AlreadyHandedOff,
    ] {
        let outcome = fixture
            .data
            .finalize_child_terminal(
                &child,
                AgentStatus::Done,
                WorkState::Idle,
                &target,
                message.clone(),
            )
            .await
            .unwrap();
        assert_eq!(outcome.disposition, expected);
        if expected == MqEnqueueDisposition::Inserted {
            reset_child_active(&fixture, &child).await;
        } else if expected == MqEnqueueDisposition::Existing {
            assert_eq!(super::mq_rows(&fixture, &target).await, 1);
            fixture
                .data
                .mq_receive(
                    &target,
                    super::selection(&outcome.entry, super::MqReceiveDisposition::Commit),
                )
                .await
                .unwrap();
        }
    }
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("active".to_owned(), "working".to_owned())
    );
    assert_eq!(super::mq_rows(&fixture, &target).await, 0);
}

/// 结果投递回 child 自己（恢复期）不构成新的接收方，不得把刚写的终态重新提升为 `working`。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_target_equals_child_keeps_work_state() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    fixture
        .data
        .set_work_state(&child, WorkState::Working)
        .await
        .unwrap();

    let outcome = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &child,
            super::terminal_input(MessageId::new(), "self delivery"),
        )
        .await
        .unwrap();
    assert_eq!(outcome.disposition, MqEnqueueDisposition::Inserted);
    assert_eq!(super::mq_rows(&fixture, &child).await, 1);
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("done".to_owned(), "idle".to_owned())
    );
}

/// 已终态 child 的重复/变化结果（含 panic 兜底）是成功 no-op，不改写任何事实。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_is_idempotent_once_landed() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");
    let id = MessageId::new();
    fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(id, "result A"),
        )
        .await
        .unwrap();
    fixture
        .data
        .set_work_state(&target, WorkState::Idle)
        .await
        .unwrap();

    let replay = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Error,
            WorkState::Working,
            &target,
            super::terminal_input(id, "panic B"),
        )
        .await
        .expect("结果 ID 已落地时重复结算必须成功 no-op");
    assert_eq!(replay.disposition, MqEnqueueDisposition::Existing);
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("done".to_owned(), "idle".to_owned()),
        "已落地结算的重复调用不得改写终态或工作意图"
    );
    assert_eq!(super::work_state(&fixture, &target).await, WorkState::Idle);
    assert_eq!(super::mq_rows(&fixture, &target).await, 1);
}

/// 结果 ID 已属于别的 thread：冲突在批内被守卫拦下，终态与工作意图都不得提交。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_conflict_does_not_write_terminal_state() {
    let fixture = super::fixture().await;
    let child = super::thread("child-thread");
    let target = super::thread("mq-thread");
    let foreign = super::thread("other-thread");
    sqlx::query(
        "INSERT INTO threads (id, cwd, created_at, updated_at, workspace_id)
         VALUES ('child-thread', '/tmp', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'ws')",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    fixture
        .data
        .set_work_state(&child, WorkState::Working)
        .await
        .unwrap();
    let id = MessageId::new();
    fixture
        .data
        .append_history(
            &foreign,
            &[PersistedPayload::Message(super::human(
                id,
                "already elsewhere",
            ))],
        )
        .await
        .unwrap();

    let error = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(id, "child done"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error.kind(), SessionResourceErrorKind::Conflict { .. }),
        "{error:?}"
    );
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("active".to_owned(), "working".to_owned())
    );
    assert_eq!(super::mq_rows(&fixture, &target).await, 0);
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_same_target_history_after_read_keeps_child_active() {
    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    let target = super::thread("mq-thread");
    reset_child_active(&fixture, &child).await;
    let id = MessageId::new();
    *fixture.transport.before_batch.lock().unwrap() = Some(format!(
        "INSERT INTO messages (message_id, thread_id, role, content)
         VALUES ('{}', '{}', 'user', 'different body')",
        id.as_uuid(),
        target.as_str()
    ));
    let outcome = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(id, "child done"),
        )
        .await
        .expect("非严格来源的同 ID 复用按已移交忽略");
    assert_eq!(
        outcome.disposition,
        MqEnqueueDisposition::AlreadyHandedOff,
        "历史已存在同 ID 时不得追加结果"
    );
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("active".to_owned(), "working".to_owned())
    );
}

/// 批前读取与提交之间的冲突由批内守卫拦下：终态不得越过守卫提交。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_finalize_guards_a_conflict_that_appears_after_the_read() {
    let fixture = super::fixture().await;
    let child = super::thread("child-thread");
    let target = super::thread("mq-thread");
    let foreign = super::thread("other-thread");
    sqlx::query(
        "INSERT INTO threads (id, cwd, created_at, updated_at, workspace_id)
         VALUES ('child-thread', '/tmp', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'ws')",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    fixture
        .data
        .set_work_state(&child, WorkState::Working)
        .await
        .unwrap();
    let id = MessageId::new();
    *fixture.transport.before_batch.lock().unwrap() = Some(format!(
        "INSERT INTO messages (message_id, thread_id, role, content)
         VALUES ('{}', '{}', 'user', 'raced elsewhere')",
        id.as_uuid(),
        foreign.as_str()
    ));

    let error = fixture
        .data
        .finalize_child_terminal(
            &child,
            AgentStatus::Done,
            WorkState::Idle,
            &target,
            super::terminal_input(id, "child done"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error.kind(), SessionResourceErrorKind::Conflict { .. }),
        "{error:?}"
    );
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("active".to_owned(), "working".to_owned())
    );
    assert_eq!(super::mq_rows(&fixture, &target).await, 0);
}

/// 无结果终态：单批条件更新同时写终态与工作意图。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_settle_terminal_without_result_commits_status_and_work_state() {
    use peri_acp_types::session_resources::TerminalSettlementOutcome;

    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    fixture
        .data
        .set_work_state(&child, WorkState::Working)
        .await
        .unwrap();

    let outcome = fixture
        .data
        .settle_terminal_without_result(&child, AgentStatus::Done, WorkState::Idle)
        .await
        .unwrap();
    assert_eq!(outcome, TerminalSettlementOutcome::Settled);
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("done".to_owned(), "idle".to_owned())
    );
}

/// 重复结算不产生第二次写入，也不覆盖既有终态。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_settle_terminal_without_result_duplicate_is_noop() {
    use peri_acp_types::session_resources::TerminalSettlementOutcome;

    let fixture = super::fixture().await;
    let child = super::thread("other-thread");
    fixture
        .data
        .settle_terminal_without_result(&child, AgentStatus::Done, WorkState::Idle)
        .await
        .unwrap();
    let replay = fixture
        .data
        .settle_terminal_without_result(&child, AgentStatus::Error, WorkState::Working)
        .await
        .unwrap();
    assert_eq!(
        replay,
        TerminalSettlementOutcome::AlreadyTerminal(AgentStatus::Done)
    );
    assert_eq!(
        super::terminal_facts(&fixture, &child).await,
        ("done".to_owned(), "idle".to_owned())
    );
}

/// 批内会话守卫拒绝不存在的 child，并按 NotFound 分类。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_settle_terminal_without_result_rejects_missing_child() {
    let fixture = super::fixture().await;
    let child = super::thread("missing-child");
    let error = fixture
        .data
        .settle_terminal_without_result(&child, AgentStatus::Done, WorkState::Idle)
        .await
        .unwrap_err();
    assert!(
        matches!(error.kind(), SessionResourceErrorKind::NotFound),
        "{error:?}"
    );
}

// ─── 关闭结算：远端尚无托管批覆写 ─────────────────────────────────────────────

fn reminder(body: &str) -> peri_acp_types::system_reminder::TrustedSystemReminder {
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("task_manager".into()),
            kind: "terminal".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Required,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: body.into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .unwrap()
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_retained_mq_settlement_commits_together() {
    use peri_acp_types::session::RetainedReminder;

    let fixture = super::fixture().await;
    let thread = super::thread("mq-thread");
    let entry = fixture
        .data
        .mq_enqueue(&thread, super::input(MessageId::new(), "retained"))
        .await
        .unwrap();

    fixture
        .data
        .settle_retained_mq(
            &thread,
            &[RetainedReminder {
                id: MessageId::new(),
                reminder: reminder("close settlement"),
            }],
            std::slice::from_ref(&entry.entry),
        )
        .await
        .unwrap();

    assert_eq!(super::history_rows(&fixture, &thread).await, 1);
    assert_eq!(super::mq_rows(&fixture, &thread).await, 0);
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_retained_mq_dropped_batch_changes_nothing() {
    use peri_acp_types::session::RetainedReminder;

    let fixture = super::fixture().await;
    let thread = super::thread("mq-thread");
    let entry = fixture
        .data
        .mq_enqueue(&thread, super::input(MessageId::new(), "retained"))
        .await
        .unwrap();
    fixture
        .data
        .inject_faults(FaultPlan {
            drop_before_send: Some("settle_retained_mq".to_owned()),
            ..Default::default()
        })
        .await;

    let error = fixture
        .data
        .settle_retained_mq(
            &thread,
            &[RetainedReminder {
                id: MessageId::new(),
                reminder: reminder("close settlement"),
            }],
            std::slice::from_ref(&entry.entry),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.kind(),
            SessionResourceErrorKind::PersistenceUncertain { .. }
        ),
        "{error:?}"
    );
    assert_eq!(
        super::history_rows(&fixture, &thread).await,
        0,
        "未提交的批次不能写入提醒"
    );
    assert_eq!(super::mq_rows(&fixture, &thread).await, 1, "待发行仍在");
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_retained_delete_failure_rolls_back_reminder_and_retry_is_idempotent() {
    use peri_acp_types::session::RetainedReminder;
    let fixture = super::fixture().await;
    let thread = super::thread("mq-thread");
    let entry = fixture
        .data
        .mq_enqueue(&thread, super::input(MessageId::new(), "retained"))
        .await
        .unwrap();
    let notices = [RetainedReminder {
        id: MessageId::new(),
        reminder: reminder("close"),
    }];
    sqlx::query(
        "CREATE TRIGGER fail_retained_delete BEFORE DELETE ON thread_mq
        FOR EACH ROW EXECUTE FUNCTION pg_temp.reject_fixture_write()",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert!(fixture
        .data
        .settle_retained_mq(&thread, &notices, std::slice::from_ref(&entry.entry))
        .await
        .is_err());
    assert_eq!(
        super::history_rows(&fixture, &thread).await,
        0,
        "提醒必须随删除失败回滚"
    );
    assert_eq!(super::mq_rows(&fixture, &thread).await, 1);
    sqlx::query("DROP TRIGGER fail_retained_delete ON thread_mq")
        .execute(&fixture.pool)
        .await
        .unwrap();
    for _ in 0..2 {
        fixture
            .data
            .settle_retained_mq(&thread, &notices, std::slice::from_ref(&entry.entry))
            .await
            .unwrap();
    }
    assert_eq!(super::history_rows(&fixture, &thread).await, 1);
    assert_eq!(super::mq_rows(&fixture, &thread).await, 0);
}
