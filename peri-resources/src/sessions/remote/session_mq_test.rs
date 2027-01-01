//! 远端 Thread MQ：条件批处理、状态判定与契约升级。
//!
//! 夹具让隔离的 PostgreSQL 测试库（同一个 [`PgTestTransport`]），因此走的是真实
//! 托管批次与账本：条件插入/删除的影响行数就是生产路径读到的证据。

use std::sync::Arc;

use peri_acp_types::messages::{BaseMessage, MessageId};
use peri_acp_types::session::{
    MessageKind, MessagePolicy, MessageSource, MqCancelOutcome, MqEnqueueDisposition, MqFilter,
    MqInput, MqReceiveDisposition, MqReceiveItem, MqReceivePurpose, MqReceiveSelection,
    MqReceiveStatus, TurnId,
};
use peri_acp_types::session_resources::SessionResourceErrorKind;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::thread::{AgentStatus, ThreadId, WorkState};
use sqlx::PgPool;

use super::generation::{ConnectionFactory, ConnectionGate};
use super::mutation::{FaultPlan, RemoteStore, StoreAccess};
use super::postgres_fixture::PgTestTransport;
use super::schema::{self, StoreId};
use super::session_data::RemoteSessionData;
use crate::sessions::data::SessionDataPort;

struct Fixture {
    pool: PgPool,
    transport: Arc<PgTestTransport>,
    data: RemoteSessionData,
}

struct MqFactory {
    transport: Arc<PgTestTransport>,
    gate: Arc<ConnectionGate>,
}

#[async_trait::async_trait]
impl ConnectionFactory for MqFactory {
    async fn connect(
        &self,
    ) -> peri_acp_types::session_resources::SessionResourceResult<RemoteStore> {
        Ok(RemoteStore::new(
            self.transport.clone(),
            StoreAccess::ReadWrite,
            self.gate.mint(),
            self.gate.clone(),
        ))
    }
}

/// 当前契约的远端库 + 两条会话行（外键不强制，与真实远端同一条件）。
async fn fixture() -> Fixture {
    let pool = crate::sessions::remote::postgres_fixture::test_pool().await;
    for statement in super::session_schema::initialization_plan() {
        sqlx::query(statement.sql).execute(&pool).await.unwrap();
    }
    sqlx::raw_sql("INSERT INTO machines VALUES ('host', 'host', 'known');
         INSERT INTO workspaces(id, machine_id, path, path_source) VALUES ('ws','host','/tmp','unverified')")
        .execute(&pool).await.unwrap();
    sqlx::query(schema::CREATE_STORE_META_SQL)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(super::ledger::CREATE_OP_LEDGER_SQL)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO peri_store_meta VALUES (0, $1, 'mq-test', $2, 'now')")
        .bind(schema::REMOTE_SCHEMA_VERSION)
        .bind(schema::STORE_CONTRACT)
        .execute(&pool)
        .await
        .unwrap();
    for thread in ["mq-thread", "other-thread"] {
        sqlx::query(
            "INSERT INTO threads (id, cwd, created_at, updated_at, workspace_id)
             VALUES ($1, '/tmp', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'ws')",
        )
        .bind(thread)
        .execute(&pool)
        .await
        .unwrap();
    }
    let transport = Arc::new(PgTestTransport::for_test(pool.clone()));
    let gate = Arc::new(ConnectionGate::default());
    let store = RemoteStore::new(
        transport.clone(),
        StoreAccess::ReadWrite,
        gate.mint(),
        gate.clone(),
    );
    let data = RemoteSessionData::with_connection_for_test(
        StoreId::mint(),
        store,
        Arc::new(MqFactory {
            transport: transport.clone(),
            gate: gate.clone(),
        }),
        gate,
    );
    Fixture {
        pool,
        transport,
        data,
    }
}

fn thread(name: &str) -> ThreadId {
    name.to_owned()
}

fn human(id: MessageId, text: &str) -> BaseMessage {
    BaseMessage::Human {
        id,
        content: text.into(),
    }
}

fn input(id: MessageId, text: &str) -> MqInput {
    MqInput {
        id,
        kind: MessageKind::Prompt,
        source: MessageSource::ChannelMessage,
        payload: PersistedPayload::Message(human(id, text)),
        policy: MessagePolicy::ensure_processing(),
        original_draft: None,
        plugin_selections: Vec::new(),
    }
}

fn terminal_input(id: MessageId, text: &str) -> MqInput {
    MqInput {
        kind: MessageKind::Defer,
        source: MessageSource::SubAgentComplete,
        ..input(id, text)
    }
}

/// 读 `(agent_status, work_state)`，用于断言「一条都没写」。
async fn terminal_facts(fixture: &Fixture, thread: &ThreadId) -> (String, String) {
    sqlx::query_as("SELECT agent_status, work_state FROM threads WHERE id = $1")
        .bind(thread.as_str())
        .fetch_one(&fixture.pool)
        .await
        .unwrap()
}

async fn work_state(fixture: &Fixture, thread: &ThreadId) -> WorkState {
    terminal_facts(fixture, thread).await.1.parse().unwrap()
}

fn selection(
    entry: &peri_acp_types::session::MqEntry,
    disposition: MqReceiveDisposition,
) -> MqReceiveSelection {
    MqReceiveSelection {
        items: vec![MqReceiveItem {
            entry: entry.clone(),
            disposition,
        }],
        purpose: MqReceivePurpose::ModelLoop,
        execution: peri_acp_types::session::ExecutionBinding {
            turn_id: TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        },
    }
}

async fn mq_rows(fixture: &Fixture, thread: &ThreadId) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM thread_mq WHERE thread_id = $1")
        .bind(thread.as_str())
        .fetch_one(&fixture.pool)
        .await
        .unwrap()
}

async fn history_rows(fixture: &Fixture, thread: &ThreadId) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE thread_id = $1")
        .bind(thread.as_str())
        .fetch_one(&fixture.pool)
        .await
        .unwrap()
}

/// 条件插入：第一次接纳，第二次复用原水位；同 ID 身份冲突只对 prompt+user_input 严格，
/// 其它来源按已移交/既有忽略。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn enqueue_is_conditional_and_conflicts_on_identity() {
    let fixture = fixture().await;
    let main = thread("mq-thread");
    let other = thread("other-thread");
    let id = MessageId::new();

    let first = fixture
        .data
        .mq_enqueue(&main, input(id, "same"))
        .await
        .unwrap();
    assert_eq!(first.disposition, MqEnqueueDisposition::Inserted);
    let again = fixture
        .data
        .mq_enqueue(&main, input(id, "same"))
        .await
        .unwrap();
    assert_eq!(again.disposition, MqEnqueueDisposition::Existing);
    assert_eq!(again.entry.enqueued_at, first.entry.enqueued_at);
    assert_eq!(mq_rows(&fixture, &main).await, 1);

    let replay = fixture
        .data
        .mq_enqueue(&main, input(id, "different"))
        .await
        .unwrap();
    assert_eq!(
        replay.disposition,
        MqEnqueueDisposition::Existing,
        "非严格来源复用旧 ID 不按冲突丢失投递"
    );

    let strict_id = MessageId::new();
    let strict = |text: &str| {
        let mut message = input(strict_id, text);
        message.source = MessageSource::UserInput;
        message
    };
    fixture
        .data
        .mq_enqueue(&main, strict("same"))
        .await
        .unwrap();
    let conflict = fixture
        .data
        .mq_enqueue(&main, strict("different"))
        .await
        .unwrap_err();
    assert!(matches!(
        conflict.kind(),
        SessionResourceErrorKind::Conflict { .. }
    ));

    let cross = fixture
        .data
        .mq_enqueue(&other, input(id, "same"))
        .await
        .unwrap_err();
    assert!(matches!(
        cross.kind(),
        SessionResourceErrorKind::Conflict { .. }
    ));
    assert_eq!(mq_rows(&fixture, &other).await, 0);
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn plugin_selection_is_part_of_input_identity_before_and_after_handoff() {
    use peri_acp_types::session::PluginSelection;

    let fixture = fixture().await;
    let thread = thread("mq-thread");
    let store = &fixture.data;
    let mut original = input(MessageId::new(), "same prompt");
    original.source = MessageSource::UserInput;
    original.plugin_selections = vec![PluginSelection::new("alpha")];
    let mut changed = original.clone();
    changed.plugin_selections = vec![PluginSelection::new("beta")];
    let first = store.mq_enqueue(&thread, original.clone()).await.unwrap();
    let pending = store.mq_enqueue(&thread, changed.clone()).await;
    assert!(matches!(
        pending.unwrap_err().kind(),
        SessionResourceErrorKind::Conflict { .. }
    ));
    let received = store
        .mq_receive(
            &thread,
            selection(&first.entry, MqReceiveDisposition::Commit),
        )
        .await
        .unwrap();
    assert_eq!(received.items[0].status, MqReceiveStatus::Committed);
    let retry = store.mq_enqueue(&thread, original).await.unwrap();
    assert_eq!(retry.disposition, MqEnqueueDisposition::AlreadyHandedOff);
    let error = store.mq_enqueue(&thread, changed).await.unwrap_err();
    assert!(matches!(
        error.kind(),
        SessionResourceErrorKind::Conflict { .. }
    ));
    assert!(store
        .mq_query(&thread, MqFilter::default())
        .await
        .unwrap()
        .is_empty());
}

/// 移交的状态判定完全由批次影响行数给出：Committed / Missing / Suppressed。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn receive_classifies_from_batch_counts() {
    let fixture = fixture().await;
    let main = thread("mq-thread");
    let entry = fixture
        .data
        .mq_enqueue(&main, input(MessageId::new(), "ship it"))
        .await
        .unwrap();

    let committed = fixture
        .data
        .mq_receive(&main, selection(&entry.entry, MqReceiveDisposition::Commit))
        .await
        .unwrap();
    assert_eq!(committed.items[0].status, MqReceiveStatus::Committed);
    assert_eq!(history_rows(&fixture, &main).await, 1);
    assert_eq!(mq_rows(&fixture, &main).await, 0);
    let (title, count): (Option<String>, i64) =
        sqlx::query_as("SELECT title, message_count FROM threads WHERE id = $1")
            .bind(main.as_str())
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(title.is_none());
    assert_eq!(count, 1);
    assert!(fixture
        .data
        .set_title_if_absent(&main, "Generated")
        .await
        .unwrap());
    assert!(!fixture
        .data
        .set_title_if_absent(&main, "Stale")
        .await
        .unwrap());
    assert!(fixture
        .data
        .replace_title_if_equal(&main, "Generated", "Upgraded")
        .await
        .unwrap());
    assert!(!fixture
        .data
        .replace_title_if_equal(&main, "Generated", "Late")
        .await
        .unwrap());
    fixture
        .data
        .update_meta(
            &main,
            &peri_acp_types::session_resources::SessionMetaPatch {
                title: Some(Some("Manual".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!fixture
        .data
        .set_title_if_absent(&main, "Late")
        .await
        .unwrap());
    assert!(!fixture
        .data
        .replace_title_if_equal(&main, "Upgraded", "Late")
        .await
        .unwrap());
    assert_eq!(
        fixture
            .data
            .load_meta(&main)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some("Manual")
    );

    // 同一选择再来一次：MQ 行已不在，什么都没写。
    let missing = fixture
        .data
        .mq_receive(&main, selection(&entry.entry, MqReceiveDisposition::Commit))
        .await
        .unwrap();
    assert_eq!(missing.items[0].status, MqReceiveStatus::Missing);
    assert_eq!(history_rows(&fixture, &main).await, 1);

    let suppressed = fixture
        .data
        .mq_enqueue(
            &main,
            MqInput {
                kind: MessageKind::Info,
                source: MessageSource::HookStopIntent,
                original_draft: None,
                ..input(MessageId::new(), "stale control")
            },
        )
        .await
        .unwrap();
    let outcome = fixture
        .data
        .mq_receive(
            &main,
            selection(&suppressed.entry, MqReceiveDisposition::Suppress),
        )
        .await
        .unwrap();
    assert_eq!(outcome.items[0].status, MqReceiveStatus::Suppressed);
    assert_eq!(history_rows(&fixture, &main).await, 1, "Suppress 不写历史");
    assert_eq!(mq_rows(&fixture, &main).await, 0);
}

/// 历史已有同 ID 不同内容：Conflict，MQ 行删除、历史不被覆盖。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn receive_conflict_keeps_history_and_drops_the_pending_row() {
    let fixture = fixture().await;
    let main = thread("mq-thread");
    let id = MessageId::new();
    let mut pending = input(id, "pending");
    pending.source = MessageSource::UserInput;
    let entry = fixture.data.mq_enqueue(&main, pending).await.unwrap();
    fixture
        .data
        .append_history(&main, &[PersistedPayload::Message(human(id, "history"))])
        .await
        .unwrap();

    let outcome = fixture
        .data
        .mq_receive(&main, selection(&entry.entry, MqReceiveDisposition::Commit))
        .await
        .unwrap();
    assert_eq!(outcome.items[0].status, MqReceiveStatus::Conflict);
    assert_eq!(mq_rows(&fixture, &main).await, 0);
    let (content,): (String,) =
        sqlx::query_as("SELECT content FROM messages WHERE thread_id = $1 AND message_id = $2")
            .bind(main.as_str())
            .bind(id.as_uuid().to_string())
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(content.contains("history"), "{content}");
    assert_eq!(history_rows(&fixture, &main).await, 1);
}

/// 历史已有同 ID 同内容：AlreadyPresent，只删 MQ 行，不重复写历史。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn receive_reports_already_present_for_the_same_content() {
    let fixture = fixture().await;
    let main = thread("mq-thread");
    let id = MessageId::new();
    let requested = input(id, "same content");
    let entry = fixture
        .data
        .mq_enqueue(&main, requested.clone())
        .await
        .unwrap();
    fixture
        .data
        .append_history(&main, &[requested.payload])
        .await
        .unwrap();

    let outcome = fixture
        .data
        .mq_receive(&main, selection(&entry.entry, MqReceiveDisposition::Commit))
        .await
        .unwrap();
    assert_eq!(outcome.items[0].status, MqReceiveStatus::AlreadyPresent);
    assert_eq!(history_rows(&fixture, &main).await, 1);
    assert_eq!(mq_rows(&fixture, &main).await, 0);
}

/// 取消按 `(thread_id, id, enqueued_at)` 删除并有条件地报告结果。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn cancel_deletes_by_watermark_and_reports_state() {
    let fixture = fixture().await;
    let main = thread("mq-thread");
    let id = MessageId::new();
    fixture
        .data
        .mq_enqueue(
            &main,
            MqInput {
                source: MessageSource::UserInput,
                original_draft: Some("cancel me".to_owned()),
                ..input(id, "cancel me")
            },
        )
        .await
        .unwrap();
    let outcome = fixture.data.mq_cancel(&main, id).await.unwrap();
    let MqCancelOutcome::Cancelled(entry) = outcome else {
        panic!("expected a cancelled row");
    };
    assert_eq!(entry.original_draft.as_deref(), Some("cancel me"));
    assert_eq!(mq_rows(&fixture, &main).await, 0);
    assert!(matches!(
        fixture.data.mq_cancel(&main, id).await.unwrap(),
        MqCancelOutcome::NotFound
    ));

    let deferred = MessageId::new();
    fixture
        .data
        .mq_enqueue(
            &main,
            MqInput {
                kind: MessageKind::Defer,
                source: MessageSource::SubAgentComplete,
                ..input(deferred, "cannot cancel")
            },
        )
        .await
        .unwrap();
    let error = fixture.data.mq_cancel(&main, deferred).await.unwrap_err();
    assert!(matches!(
        error.kind(),
        SessionResourceErrorKind::InvalidInput { .. }
    ));
    assert_eq!(mq_rows(&fixture, &main).await, 1);
}

/// 查询走一致读取并按 `(enqueued_at, id)` 升序；清理与删除树都显式删行。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn query_clear_and_tree_deletion_follow_the_thread_scope() {
    let fixture = fixture().await;
    let main = thread("mq-thread");
    let other = thread("other-thread");
    let ids = [MessageId::new(), MessageId::new()];
    let indexed_entries = ids.iter().enumerate();
    for (index, id) in indexed_entries {
        fixture
            .data
            .mq_enqueue(&main, input(*id, &format!("message {index}")))
            .await
            .unwrap();
    }
    let entries = fixture
        .data
        .mq_query(&main, MqFilter::default())
        .await
        .unwrap();
    assert_eq!(
        entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        ids
    );
    assert!(
        fixture
            .data
            .mq_query(&other, MqFilter::default())
            .await
            .unwrap()
            .is_empty(),
        "MQ 只按 thread 作用域读取"
    );

    fixture.data.mq_clear(&main).await.unwrap();
    assert_eq!(mq_rows(&fixture, &main).await, 0);

    fixture
        .data
        .mq_enqueue(&main, input(MessageId::new(), "pending"))
        .await
        .unwrap();
    fixture.data.delete_tree(&main).await.unwrap();
    let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM thread_mq")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

/// 远端首次接纳合格输入，原执行已停止也不影响其资格。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_acceptance_grants_work_after_stop() {
    use peri_acp_types::thread::WorkState;

    let fixture = fixture().await;
    let thread = thread("mq-thread");

    fixture
        .data
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();
    fixture
        .data
        .mq_enqueue(&thread, input(MessageId::new(), "wake"))
        .await
        .unwrap();
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Working
    );

    fixture
        .data
        .set_work_state(&thread, WorkState::Stopped)
        .await
        .unwrap();
    fixture
        .data
        .mq_enqueue(&thread, input(MessageId::new(), "stopped-stays"))
        .await
        .unwrap();
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Working,
        "新的 EnsureProcessing 首次接纳时获得资格"
    );
}

/// 终态 thread 的迟到接纳不得重新授予续跑意图。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_acceptance_does_not_promote_terminal_thread() {
    use peri_acp_types::thread::WorkState;

    let fixture = fixture().await;
    let thread = thread("mq-thread");
    sqlx::query("UPDATE threads SET agent_status = 'error' WHERE id = $1")
        .bind(thread.as_str())
        .execute(&fixture.pool)
        .await
        .unwrap();

    fixture
        .data
        .mq_enqueue(&thread, input(MessageId::new(), "late wake"))
        .await
        .unwrap();
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Idle,
        "终态 thread 不因消息接纳变成待续跑"
    );
}

/// 已移交历史的消息重复接纳不能重新授予执行资格。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_reaccepting_handed_off_message_keeps_idle() {
    use peri_acp_types::thread::WorkState;

    let fixture = fixture().await;
    let thread = thread("mq-thread");
    let id = MessageId::new();
    let enqueued = fixture
        .data
        .mq_enqueue(&thread, input(id, "wake"))
        .await
        .unwrap();
    fixture
        .data
        .mq_receive(
            &thread,
            selection(&enqueued.entry, MqReceiveDisposition::Commit),
        )
        .await
        .unwrap();
    fixture
        .data
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();

    let again = fixture
        .data
        .mq_enqueue(&thread, input(id, "wake"))
        .await
        .unwrap();
    assert_eq!(again.disposition, MqEnqueueDisposition::AlreadyHandedOff);
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Idle
    );

    // 稳定 ID（ACP v2 幂等键派生）下，prompt+user_input 同 ID 不同正文不是重试而是冲突。
    let mut strict_replay = input(id, "edited after hand off");
    strict_replay.source = MessageSource::UserInput;
    let changed = fixture
        .data
        .mq_enqueue(&thread, strict_replay)
        .await
        .unwrap_err();
    assert!(
        matches!(changed.kind(), SessionResourceErrorKind::Conflict { .. }),
        "同 ID 已移交的正文必须一致: {changed:?}"
    );
}

/// 收尾收敛：待处理的 `EnsureProcessing` 阻止写 `idle`；`stopped` 不被解除。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_settle_after_turn_respects_pending_work_and_stop() {
    use peri_acp_types::thread::WorkState;

    let fixture = fixture().await;
    let thread = thread("mq-thread");

    fixture
        .data
        .set_work_state(&thread, WorkState::Working)
        .await
        .unwrap();
    fixture
        .data
        .mq_enqueue(&thread, input(MessageId::new(), "still-pending"))
        .await
        .unwrap();
    assert!(!fixture
        .data
        .settle_work_state_after_turn(&thread)
        .await
        .unwrap());
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Working,
        "仍有待处理工作时不写 idle"
    );

    fixture.data.mq_clear(&thread).await.unwrap();
    assert!(fixture
        .data
        .settle_work_state_after_turn(&thread)
        .await
        .unwrap());
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Idle
    );

    fixture
        .data
        .set_work_state(&thread, WorkState::Stopped)
        .await
        .unwrap();
    assert!(!fixture
        .data
        .settle_work_state_after_turn(&thread)
        .await
        .unwrap());
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Stopped
    );
}

/// 同 ID 不同内容的接纳冲突不得改变目标工作意图（批次已提交也不例外）。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_conflicting_reacceptance_does_not_promote_work_state() {
    use peri_acp_types::thread::WorkState;

    let fixture = fixture().await;
    let thread = thread("mq-thread");
    let id = MessageId::new();
    let mut original = input(id, "first");
    original.source = MessageSource::UserInput;
    let mut changed = original.clone();
    changed.payload = PersistedPayload::Message(human(id, "different content"));
    fixture
        .data
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();
    fixture.data.mq_enqueue(&thread, original).await.unwrap();
    fixture
        .data
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();

    assert!(
        fixture.data.mq_enqueue(&thread, changed).await.is_err(),
        "同 ID 不同内容必须冲突"
    );
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Idle,
        "失败的接纳不得提升工作意图"
    );
}

/// 同 ID 重试时存储侧文本可能被重新序列化；`same_payload` 判定为同一条时不重复提升。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_normalized_retry_keeps_work_intent() {
    use peri_acp_types::thread::WorkState;

    let fixture = fixture().await;
    let thread = thread("mq-thread");
    let id = MessageId::new();
    fixture
        .data
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();
    fixture
        .data
        .mq_enqueue(&thread, input(id, "wake"))
        .await
        .unwrap();
    fixture
        .data
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();
    // 语义相同、文本不同：模拟存储侧重新序列化。
    sqlx::query("UPDATE thread_mq SET payload_json = payload_json || ' ' WHERE id = $1")
        .bind(id.as_uuid().to_string())
        .execute(&fixture.pool)
        .await
        .unwrap();

    let again = fixture
        .data
        .mq_enqueue(&thread, input(id, "wake"))
        .await
        .unwrap();
    assert_eq!(again.disposition, MqEnqueueDisposition::Existing);
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Idle,
        "相同消息不得重复授予执行资格"
    );
}

/// #342 回归按单批接纳语义适配：插入与提升同批，提升失败时整批不生效；同一 ID
/// 重试才真正接纳并提升，不会留下 `idle + pending`。
#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn remote_promotion_failure_surfaces_and_same_id_retry_promotes() {
    let fixture = fixture().await;
    let thread = thread("mq-thread");
    let id = MessageId::new();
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
        .mq_enqueue(&thread, input(id, "wake"))
        .await
        .expect_err("a failed promotion must not be reported as an accepted enqueue");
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
        mq_rows(&fixture, &thread).await,
        0,
        "插入必须随提升失败一起回滚，等待同一 ID 重试"
    );
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Idle,
        "首次接纳失败时不能留下 idle + pending"
    );

    sqlx::query("DROP TRIGGER fail_work_promote ON threads")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let again = fixture
        .data
        .mq_enqueue(&thread, input(id, "wake"))
        .await
        .unwrap();
    assert_eq!(again.disposition, MqEnqueueDisposition::Inserted);
    assert_eq!(
        fixture.data.load_meta(&thread).await.unwrap().work_state,
        WorkState::Working,
        "同一 ID 重试必须完成提升"
    );
    assert_eq!(mq_rows(&fixture, &thread).await, 1);
}

#[path = "session_settlement_test.rs"]
mod settlement_tests;

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn receive_filter_skips_unselected_drafts_before_limiting_the_page() {
    let fixture = fixture().await;
    let thread = thread("mq-thread");
    let store = &fixture.data;
    let selected = MessageId::new();
    let event = MessageId::new();
    for (id, source) in [
        (MessageId::new(), MessageSource::UserInput),
        (selected, MessageSource::UserInput),
        (event, MessageSource::ChannelMessage),
    ] {
        let row = MqInput {
            source,
            ..input(id, "message")
        };
        store.mq_enqueue(&thread, row).await.unwrap();
    }
    for (selection, expected) in [(vec![], event), (vec![selected], selected)] {
        let rows = store
            .mq_query(
                &thread,
                MqFilter {
                    selected_user_inputs: Some(selection),
                    limit: Some(1),
                    ..MqFilter::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, expected);
    }
    let rows = store.mq_query(&thread, MqFilter::default()).await.unwrap();
    assert_eq!(rows.len(), 3);
}
