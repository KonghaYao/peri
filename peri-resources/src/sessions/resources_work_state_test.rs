//! durable 工作意图与上下文占用：门面写入的真实库行为。
//!
//! 两列都是「最后提交的快照」：只写自己，不碰 `updated_at`——否则每一轮 turn 都会
//! 改写会话排序时间。断言以读回的可观察事实为准。

use super::Fixture;
use peri_acp_types::session_resources::{SessionResourceErrorKind, SessionResources};
use peri_acp_types::thread::ThreadId;
use peri_acp_types::thread::WorkState;

use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session::{MessageKind, MessagePolicy, MessageSource, MqInput};
use peri_acp_types::store::PersistedPayload;

/// 固定会话的 `updated_at`：若写入顺手更新了它，哨兵值就会被当前时间替换。
async fn freeze_updated_at(fixture: &Fixture, id: &ThreadId) -> peri_acp_types::thread::ThreadMeta {
    sqlx::query("UPDATE threads SET updated_at = '2000-01-01T00:00:00Z' WHERE id = ?1")
        .bind(id.as_str())
        .execute(fixture.facade.local_pool())
        .await
        .unwrap();
    fixture.facade.load_session_meta(id).await.unwrap()
}

#[tokio::test]
async fn work_state_writes_round_trip_without_touching_updated_at() {
    let fixture = Fixture::new().await;
    fixture.create("session").await;
    let id = ThreadId::from("session".to_owned());
    let before = freeze_updated_at(&fixture, &id).await;
    assert_eq!(before.work_state, WorkState::Idle);

    fixture
        .facade
        .set_work_state(&id, WorkState::Working)
        .await
        .unwrap();
    let working = fixture.facade.load_session_meta(&id).await.unwrap();
    assert_eq!(working.work_state, WorkState::Working);
    assert_eq!(
        working.updated_at, before.updated_at,
        "工作意图不是会话活动，不得改写排序时间"
    );

    fixture
        .facade
        .set_work_state(&id, WorkState::Stopped)
        .await
        .unwrap();
    let stopped = fixture.facade.load_session_meta(&id).await.unwrap();
    assert_eq!(stopped.work_state, WorkState::Stopped);
    assert_eq!(stopped.updated_at, before.updated_at);
}

#[tokio::test]
async fn automatic_work_respects_a_stop_committed_by_another_host() {
    let fixture = Fixture::new().await;
    let id = "automatic".to_owned();
    fixture.create(&id).await;
    let other = fixture.second_host().await;
    let before = freeze_updated_at(&fixture, &id).await;
    assert_eq!(before.work_state, WorkState::Idle);
    assert!(fixture.facade.try_begin_automatic_work(&id).await.unwrap());
    assert!(other.try_begin_automatic_work(&id).await.unwrap());

    // 甲已看到 working，乙在甲真正准入之前提交停止。
    let stale = fixture.facade.load_session_meta(&id).await.unwrap();
    assert_eq!(stale.work_state, WorkState::Working);
    other.set_work_state(&id, WorkState::Stopped).await.unwrap();
    for _ in 0..3 {
        assert!(!fixture.facade.try_begin_automatic_work(&id).await.unwrap());
    }
    let after = other.load_session_meta(&id).await.unwrap();
    assert_eq!(after.work_state, WorkState::Stopped);
    assert_eq!(after.updated_at, before.updated_at);

    // 显式操作仍能恢复。
    other.set_work_state(&id, WorkState::Working).await.unwrap();
    assert!(fixture.facade.try_begin_automatic_work(&id).await.unwrap());
}

#[tokio::test]
async fn automatic_work_cannot_restart_a_settled_child() {
    let fixture = Fixture::new().await;
    let id = "finished".to_owned();
    fixture.create(&id).await;
    for (status, state) in [
        ("done", "working"),
        ("cancelled", "idle"),
        ("error", "idle"),
    ] {
        sqlx::query("UPDATE threads SET agent_status = ?1, work_state = ?2 WHERE id = ?3")
            .bind(status)
            .bind(state)
            .bind(&id)
            .execute(fixture.facade.local_pool())
            .await
            .unwrap();
        assert!(!fixture.facade.try_begin_automatic_work(&id).await.unwrap());
        let meta = fixture.facade.load_session_meta(&id).await.unwrap();
        assert_eq!(meta.agent_status.as_str(), status);
        assert_eq!(meta.work_state, state.parse::<WorkState>().unwrap());
    }
}

#[tokio::test]
async fn automatic_work_does_not_claim_success_on_rejected_or_ignored_updates() {
    let fixture = Fixture::new().await;
    let id = "automatic-trigger".to_owned();
    fixture.create(&id).await;
    fixture
        .facade
        .set_work_state(&id, WorkState::Working)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TRIGGER reject_automatic BEFORE UPDATE OF work_state ON threads
         WHEN OLD.work_state = 'working' BEGIN SELECT RAISE(ABORT, 'rejected'); END;
         CREATE TRIGGER skip_automatic BEFORE UPDATE OF work_state ON threads
         WHEN OLD.work_state = 'idle' BEGIN SELECT RAISE(IGNORE); END;",
    )
    .execute(fixture.facade.local_pool())
    .await
    .unwrap();
    assert!(fixture.facade.try_begin_automatic_work(&id).await.is_err());
    sqlx::query("DROP TRIGGER reject_automatic")
        .execute(fixture.facade.local_pool())
        .await
        .unwrap();
    fixture
        .facade
        .set_work_state(&id, WorkState::Idle)
        .await
        .unwrap();
    let error = fixture
        .facade
        .try_begin_automatic_work(&id)
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        SessionResourceErrorKind::Conflict { .. }
    ));
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&id)
            .await
            .unwrap()
            .work_state,
        WorkState::Idle
    );
}

#[tokio::test]
async fn automatic_work_does_not_overwrite_unknown_work_state() {
    let fixture = Fixture::new().await;
    let id = "automatic-corrupt".to_owned();
    fixture.create(&id).await;
    sqlx::raw_sql(
        "PRAGMA ignore_check_constraints = ON;
         UPDATE threads SET work_state = 'unknown' WHERE id = 'automatic-corrupt';
         PRAGMA ignore_check_constraints = OFF;",
    )
    .execute(fixture.facade.local_pool())
    .await
    .unwrap();

    let error = fixture
        .facade
        .try_begin_automatic_work(&id)
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        SessionResourceErrorKind::Corrupt { .. }
    ));
    let state: String = sqlx::query_scalar("SELECT work_state FROM threads WHERE id = ?1")
        .bind(&id)
        .fetch_one(fixture.facade.local_pool())
        .await
        .unwrap();
    assert_eq!(state, "unknown");
}

#[tokio::test]
async fn automatic_work_cannot_bypass_an_unresolved_write() {
    let fixture = Fixture::new().await;
    let id = "automatic-uncertain".to_owned();
    fixture.create(&id).await;
    fixture.facade.gate.mark_pending_uncertain(&id);
    let error = fixture
        .facade
        .try_begin_automatic_work(&id)
        .await
        .unwrap_err();
    assert!(error.is_persistence_uncertain());
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&id)
            .await
            .unwrap()
            .work_state,
        WorkState::Idle
    );
}

#[tokio::test]
async fn writable_handles_share_the_canonical_dispatch_namespace() {
    let fixture = Fixture::new().await;
    let second = fixture.second_host().await;
    let path = tokio::fs::canonicalize(fixture._db.path().join("threads.db"))
        .await
        .unwrap();
    assert_eq!(
        fixture.facade.local_dispatch_namespace(),
        Some(path.as_path())
    );
    assert_eq!(second.local_dispatch_namespace(), Some(path.as_path()));
}

#[tokio::test]
async fn context_usage_writes_round_trip_without_touching_updated_at() {
    let fixture = Fixture::new().await;
    fixture.create("session").await;
    let id = ThreadId::from("session".to_owned());
    let before = freeze_updated_at(&fixture, &id).await;
    assert_eq!(before.context_usage_tokens, None);

    fixture
        .facade
        .set_context_usage(&id, Some(4096))
        .await
        .unwrap();
    let known = fixture.facade.load_session_meta(&id).await.unwrap();
    assert_eq!(known.context_usage_tokens, Some(4096));
    assert_eq!(
        known.updated_at, before.updated_at,
        "占用快照不是会话活动，不得改写排序时间"
    );

    fixture.facade.set_context_usage(&id, None).await.unwrap();
    let unknown = fixture.facade.load_session_meta(&id).await.unwrap();
    assert_eq!(unknown.context_usage_tokens, None, "未知占用必须写回 NULL");
    assert_eq!(unknown.updated_at, before.updated_at);
}

/// 目标 thread 不存在时单列写入必须失败：0 行不是「已提交」。
#[tokio::test]
async fn work_state_write_to_missing_thread_is_not_found() {
    let fixture = Fixture::new().await;
    let missing = ThreadId::from("missing".to_owned());
    let error = fixture
        .facade
        .try_begin_automatic_work(&missing)
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), SessionResourceErrorKind::NotFound));

    let error = fixture
        .facade
        .set_work_state(&missing, WorkState::Working)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.kind(),
            peri_acp_types::session_resources::SessionResourceErrorKind::NotFound
        ),
        "缺失 thread 必须是 NotFound：{error:?}"
    );

    let error = fixture
        .facade
        .set_context_usage(&missing, Some(1))
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        peri_acp_types::session_resources::SessionResourceErrorKind::NotFound
    ));
}

fn pending_input(text: &str, source: MessageSource, policy: MessagePolicy) -> MqInput {
    let id = peri_acp_types::messages::MessageId::new();
    MqInput {
        id,
        kind: MessageKind::Prompt,
        source,
        payload: PersistedPayload::Message(BaseMessage::Human {
            id,
            content: text.into(),
        }),
        policy,
        original_draft: None,
        plugin_selections: Vec::new(),
    }
}

/// 新到的通道消息具有独立运行资格，旧 turn 收尾不得覆盖它。
#[tokio::test]
async fn settle_work_state_keeps_working_while_processing_is_pending() {
    let fixture = Fixture::new().await;
    fixture.create("settle-pending").await;
    let id = ThreadId::from("settle-pending".to_owned());
    fixture
        .facade
        .set_work_state(&id, WorkState::Working)
        .await
        .unwrap();
    fixture
        .facade
        .mq_enqueue(
            &id,
            pending_input(
                "still queued",
                MessageSource::ChannelMessage,
                MessagePolicy::ensure_processing(),
            ),
        )
        .await
        .unwrap();

    let written = fixture
        .facade
        .settle_work_state_after_turn(&id)
        .await
        .unwrap();
    assert!(!written, "有待处理消息时收尾不得写入 idle");
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&id)
            .await
            .unwrap()
            .work_state,
        WorkState::Working
    );
}

/// 被动通知和未获发送准入的用户草稿均不能延长当前运行。
#[tokio::test]
async fn settle_work_state_returns_working_to_idle_without_pending_work() {
    let fixture = Fixture::new().await;
    fixture.create("settle-idle").await;
    let id = ThreadId::from("settle-idle".to_owned());
    fixture
        .facade
        .set_work_state(&id, WorkState::Working)
        .await
        .unwrap();
    for input in [
        pending_input(
            "info only",
            MessageSource::ChannelMessage,
            MessagePolicy::passive(),
        ),
        pending_input(
            "unselected draft",
            MessageSource::UserInput,
            MessagePolicy::ensure_processing(),
        ),
    ] {
        fixture.facade.mq_enqueue(&id, input).await.unwrap();
    }

    assert!(
        fixture
            .facade
            .settle_work_state_after_turn(&id)
            .await
            .unwrap(),
        "没有待处理工作应写入 idle"
    );
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&id)
            .await
            .unwrap()
            .work_state,
        WorkState::Idle
    );
    assert!(
        !fixture
            .facade
            .settle_work_state_after_turn(&id)
            .await
            .unwrap(),
        "已 idle 的 thread 收尾不产生写入"
    );
}

/// 收尾不解除显式停止：`stopped` 保持到下一次执行准入。
#[tokio::test]
async fn settle_work_state_does_not_lift_stopped() {
    let fixture = Fixture::new().await;
    fixture.create("settle-stopped").await;
    let id = ThreadId::from("settle-stopped".to_owned());
    fixture
        .facade
        .set_work_state(&id, WorkState::Stopped)
        .await
        .unwrap();

    assert!(
        !fixture
            .facade
            .settle_work_state_after_turn(&id)
            .await
            .unwrap(),
        "stopped 不在收尾的写入条件里"
    );
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&id)
            .await
            .unwrap()
            .work_state,
        WorkState::Stopped
    );
}

/// 默认 idle 结算（mock / 其他 adapter 的兜底）只把 `working` 收敛为 `idle`。
///
/// 两个真实 adapter 都覆盖了该方法；这里直接调用默认实现，锁定不覆盖显式停止
/// 的条件写语义。
#[tokio::test]
async fn default_settle_work_state_only_rewrites_working() {
    let fixture = Fixture::new().await;
    fixture.create("default-settle").await;
    let id = ThreadId::from("default-settle".to_owned());
    let port = fixture.facade.gate.data().clone();

    for state in [WorkState::Stopped, WorkState::Idle] {
        port.set_work_state(&id, state).await.unwrap();
        assert!(
            !crate::sessions::data::settle_work_state_after_turn_default(port.as_ref(), &id)
                .await
                .unwrap(),
            "只有 working 才允许默认收尾写入"
        );
        assert_eq!(
            fixture
                .facade
                .load_session_meta(&id)
                .await
                .unwrap()
                .work_state,
            state
        );
    }

    port.set_work_state(&id, WorkState::Working).await.unwrap();
    assert!(
        crate::sessions::data::settle_work_state_after_turn_default(port.as_ref(), &id)
            .await
            .unwrap(),
        "working 必须收敛为 idle"
    );
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&id)
            .await
            .unwrap()
            .work_state,
        WorkState::Idle
    );
}
