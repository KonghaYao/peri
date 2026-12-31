//! 门面的 Thread MQ 行为：写操作经 mutation 门禁、查询只读，语义与数据面一致。
//!
//! 这里只验证**接线**（门禁、转发、提交后才可见）；逐条事务语义由
//! `sqlite_store::session_mq_tests` 与 `remote::session_mq_tests` 覆盖。

use peri_acp_types::messages::MessageId;
use peri_acp_types::session::{
    ExecutionBinding, MessageKind, MessagePolicy, MessageSource, MqCancelOutcome,
    MqEnqueueDisposition, MqEntry, MqFilter, MqInput, MqReceiveDisposition, MqReceiveItem,
    MqReceiveOutcome, MqReceivePurpose, MqReceiveSelection, MqReceiveStatus, TurnId,
};
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::thread::ThreadId;
use peri_acp_types::thread::WorkState;

use super::Fixture;

fn input(id: MessageId, text: &str) -> MqInput {
    with_policy(
        id,
        text,
        MessageKind::Prompt,
        MessagePolicy::ensure_processing(),
    )
}

fn event(id: MessageId, text: &str) -> MqInput {
    MqInput {
        source: MessageSource::ChannelMessage,
        ..input(id, text)
    }
}

fn with_policy(id: MessageId, text: &str, kind: MessageKind, policy: MessagePolicy) -> MqInput {
    MqInput {
        id,
        kind,
        source: MessageSource::UserInput,
        payload: PersistedPayload::Message(peri_acp_types::messages::BaseMessage::Human {
            id,
            content: text.into(),
        }),
        policy,
        original_draft: None,
        plugin_selections: Vec::new(),
    }
}

fn selection(entry: MqEntry, disposition: MqReceiveDisposition) -> MqReceiveSelection {
    MqReceiveSelection {
        items: vec![MqReceiveItem { entry, disposition }],
        purpose: MqReceivePurpose::ModelLoop,
        execution: peri_acp_types::session::ExecutionBinding {
            turn_id: TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        },
    }
}

/// 入队、查询、取消、移交都经门面完成；查询是只读投影，不消费。
#[tokio::test]
async fn facade_exposes_the_thread_mq_surface() {
    let fixture = Fixture::new().await;
    fixture.create("mq-facade").await;
    let thread: ThreadId = "mq-facade".to_owned();
    let id = MessageId::new();
    let enqueued = fixture
        .facade
        .mq_enqueue(&thread, input(id, "hello"))
        .await
        .unwrap();
    assert_eq!(enqueued.disposition, MqEnqueueDisposition::Inserted);

    let listed = fixture
        .facade
        .mq_query(
            &thread,
            MqFilter {
                user_input_only: true,
                ..MqFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);

    let again = fixture
        .facade
        .mq_enqueue(&thread, input(id, "hello"))
        .await
        .unwrap();
    assert_eq!(again.disposition, MqEnqueueDisposition::Existing);

    let received: MqReceiveOutcome = fixture
        .facade
        .mq_receive(
            &thread,
            selection(enqueued.entry.clone(), MqReceiveDisposition::Commit),
        )
        .await
        .unwrap();
    assert_eq!(received.items[0].status, MqReceiveStatus::Committed);
    assert!(fixture
        .facade
        .mq_query(&thread, MqFilter::default())
        .await
        .unwrap()
        .is_empty());

    // 移交后的历史事实成立：计数已维护；已有标题不被派生标题覆盖（派生只在标题为空时生效，
    // 逐条规则见 `sqlite_store::session_mq_tests::receive_maintains_count_without_naming_thread`）。
    let meta = fixture.facade.load_session_meta(&thread).await.unwrap();
    assert_eq!(meta.message_count, 1);
    assert_eq!(meta.title.as_deref(), Some("session mq-facade"));
    assert!(matches!(
        fixture.facade.mq_cancel(&thread, id).await.unwrap(),
        MqCancelOutcome::AlreadyHandedOff
    ));
}

#[tokio::test]
async fn plugin_selection_is_part_of_input_identity_before_and_after_handoff() {
    use peri_acp_types::session::PluginSelection;
    use peri_acp_types::session_resources::SessionResourceErrorKind;

    let fixture = Fixture::new().await;
    fixture.create("mq-plugins").await;
    let thread: ThreadId = "mq-plugins".to_owned();
    let store = &fixture.facade;
    let mut original = input(MessageId::new(), "same prompt");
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
            selection(first.entry, MqReceiveDisposition::Commit),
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

/// 取消返回整行原稿；清理只作用于本 thread。
#[tokio::test]
async fn facade_cancel_and_clear_follow_the_thread_scope() {
    let fixture = Fixture::new().await;
    fixture.create("mq-cancel").await;
    fixture.create("mq-other").await;
    let thread: ThreadId = "mq-cancel".to_owned();
    let other: ThreadId = "mq-other".to_owned();
    let id = MessageId::new();
    fixture
        .facade
        .mq_enqueue(
            &thread,
            MqInput {
                original_draft: Some("draft".to_owned()),
                ..input(id, "draft")
            },
        )
        .await
        .unwrap();
    fixture
        .facade
        .mq_enqueue(&other, input(MessageId::new(), "other"))
        .await
        .unwrap();

    let cancelled = fixture.facade.mq_cancel(&thread, id).await.unwrap();
    let MqCancelOutcome::Cancelled(entry) = cancelled else {
        panic!("expected a cancelled row");
    };
    assert_eq!(entry.original_draft.as_deref(), Some("draft"));
    assert_eq!(
        fixture
            .facade
            .mq_query(&other, MqFilter::default())
            .await
            .unwrap()
            .len(),
        1,
        "别的 thread 的待发项不受影响"
    );

    fixture.facade.mq_clear(&thread).await.unwrap();
    assert!(fixture
        .facade
        .mq_query(&thread, MqFilter::default())
        .await
        .unwrap()
        .is_empty());
}

/// MQ 接纳维护目标工作意图：`EnsureProcessing` 把 `idle` 提升为 `working`（§5.2）。
#[tokio::test]
async fn mq_acceptance_promotes_idle_work_state_for_ensure_processing() {
    let fixture = Fixture::new().await;
    fixture.create("mq-work-state").await;
    let thread: ThreadId = "mq-work-state".to_owned();
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&thread)
            .await
            .unwrap()
            .work_state,
        WorkState::Idle
    );

    fixture
        .facade
        .mq_enqueue(&thread, event(MessageId::new(), "wake"))
        .await
        .unwrap();
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&thread)
            .await
            .unwrap()
            .work_state,
        WorkState::Working,
        "需要推动目标继续工作的消息必须授予续跑意图"
    );
}

/// 新输入拥有独立资格，Passive / Info / ContinueCurrentRun 不授予执行资格。
#[tokio::test]
async fn mq_acceptance_grants_fresh_work_and_ignores_passive() {
    let fixture = Fixture::new().await;
    fixture.create("mq-stopped").await;
    fixture.create("mq-passive").await;
    let stopped: ThreadId = "mq-stopped".to_owned();
    let passive: ThreadId = "mq-passive".to_owned();
    fixture
        .facade
        .set_work_state(&stopped, WorkState::Stopped)
        .await
        .unwrap();

    fixture
        .facade
        .mq_enqueue(&stopped, event(MessageId::new(), "later"))
        .await
        .unwrap();
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&stopped)
            .await
            .unwrap()
            .work_state,
        WorkState::Working,
        "新输入首次接纳获得自己的资格"
    );

    // Info 的默认策略就是 Passive；ContinueCurrentRun 也只在同一执行内生效。
    for policy in [
        MessagePolicy::passive(),
        MessagePolicy::continue_current_run(ExecutionBinding {
            turn_id: TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        }),
        MessagePolicy::stop_current_run(ExecutionBinding {
            turn_id: TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        }),
    ] {
        fixture
            .facade
            .mq_enqueue(
                &passive,
                with_policy(MessageId::new(), "not work", MessageKind::Info, policy),
            )
            .await
            .unwrap();
    }
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&passive)
            .await
            .unwrap()
            .work_state,
        WorkState::Idle,
        "非 EnsureProcessing 策略不得自行授予执行资格"
    );
}

/// 同 ID 重投不重新授予执行资格。
#[tokio::test]
async fn duplicate_mq_acceptance_does_not_restore_work_state() {
    let fixture = Fixture::new().await;
    fixture.create("mq-duplicate").await;
    let thread: ThreadId = "mq-duplicate".to_owned();
    let id = MessageId::new();
    fixture
        .facade
        .mq_enqueue(&thread, event(id, "wake"))
        .await
        .unwrap();
    fixture
        .facade
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();

    let again = fixture
        .facade
        .mq_enqueue(&thread, event(id, "wake"))
        .await
        .unwrap();
    assert_eq!(again.disposition, MqEnqueueDisposition::Existing);
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&thread)
            .await
            .unwrap()
            .work_state,
        WorkState::Idle,
        "重投不重启执行"
    );
}

/// 终态 thread 的迟到 `EnsureProcessing` 接纳不得重新授予续跑意图。
#[tokio::test]
async fn mq_acceptance_does_not_promote_terminal_thread() {
    use peri_acp_types::session_resources::SessionMetaPatch;
    use peri_acp_types::thread::AgentStatus;

    let fixture = Fixture::new().await;
    fixture.create("mq-terminal").await;
    let thread: ThreadId = "mq-terminal".to_owned();
    fixture
        .facade
        .update_session_meta(
            &thread,
            &SessionMetaPatch {
                status: Some(AgentStatus::Error),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    fixture
        .facade
        .mq_enqueue(&thread, event(MessageId::new(), "late wake"))
        .await
        .unwrap();
    let meta = fixture.facade.load_session_meta(&thread).await.unwrap();
    assert_eq!(meta.agent_status, AgentStatus::Error);
    assert_eq!(
        meta.work_state,
        WorkState::Idle,
        "终态 thread 不因消息接纳变成待续跑"
    );
}

/// 已移交历史的消息不再要求继续处理：重复接纳不能把它重新提升为 `working`。
#[tokio::test]
async fn reaccepting_handed_off_message_keeps_idle_work_state() {
    let fixture = Fixture::new().await;
    fixture.create("mq-handoff").await;
    let thread: ThreadId = "mq-handoff".to_owned();
    let id = MessageId::new();
    let enqueued = fixture
        .facade
        .mq_enqueue(&thread, event(id, "wake"))
        .await
        .unwrap();
    fixture
        .facade
        .mq_receive(
            &thread,
            selection(enqueued.entry.clone(), MqReceiveDisposition::Commit),
        )
        .await
        .unwrap();
    fixture
        .facade
        .set_work_state(&thread, WorkState::Idle)
        .await
        .unwrap();

    let again = fixture
        .facade
        .mq_enqueue(&thread, event(id, "wake"))
        .await
        .unwrap();
    assert_eq!(again.disposition, MqEnqueueDisposition::AlreadyHandedOff);
    assert_eq!(
        fixture
            .facade
            .load_session_meta(&thread)
            .await
            .unwrap()
            .work_state,
        WorkState::Idle,
        "已移交的消息不再构成继续工作的意图"
    );
}

#[tokio::test]
async fn stop_clears_only_the_admitted_input_and_replay_cannot_restore_it() {
    let fixture = Fixture::new().await;
    let id = "mq-stop-order".to_owned();
    fixture.create(&id).await;
    let store = &fixture.facade;
    let a = event(MessageId::new(), "A");
    let mut b = event(MessageId::new(), "B");
    b.source = MessageSource::ShellComplete;
    let mut draft = input(MessageId::new(), "unsent");
    draft.original_draft = Some("unsent".to_owned());
    store.mq_enqueue(&id, draft).await.unwrap();
    // The direct prompt also gets its grant at host admission. Merely
    // recording it after the user has cancelled cannot grant it a second run.
    store
        .mq_enqueue(&id, input(MessageId::new(), "direct"))
        .await
        .unwrap();
    assert_eq!(
        store.load_session_meta(&id).await.unwrap().work_state,
        WorkState::Idle
    );
    let a_entry = store.mq_enqueue(&id, a.clone()).await.unwrap().entry;
    store.stop_work_for_inputs(&id, &[a.id]).await.unwrap();
    store.mq_enqueue(&id, a.clone()).await.unwrap();
    assert_eq!(
        store.load_session_meta(&id).await.unwrap().work_state,
        WorkState::Stopped
    );
    store
        .mq_receive(&id, selection(a_entry, MqReceiveDisposition::Commit))
        .await
        .unwrap();
    store.mq_enqueue(&id, a.clone()).await.unwrap();
    assert_eq!(
        store.load_session_meta(&id).await.unwrap().work_state,
        WorkState::Stopped
    );
    let b_entry = store.mq_enqueue(&id, b.clone()).await.unwrap().entry;
    store.stop_work_for_inputs(&id, &[a.id]).await.unwrap();
    assert_eq!(
        store.load_session_meta(&id).await.unwrap().work_state,
        WorkState::Working
    );
    store
        .mq_receive(&id, selection(b_entry, MqReceiveDisposition::Commit))
        .await
        .unwrap();
    assert!(store.settle_work_state_after_turn(&id).await.unwrap());
    let mut conflict = event(b.id, "different result");
    conflict.source = MessageSource::ShellComplete;
    assert!(store.mq_enqueue(&id, conflict).await.is_err());
    assert_eq!(
        store.load_session_meta(&id).await.unwrap().work_state,
        WorkState::Idle
    );
}

#[tokio::test]
async fn a_late_recovery_reminder_cannot_reopen_stopped_work() {
    let fixture = Fixture::new().await;
    let thread = "stopped-recovery".to_owned();
    fixture.create(&thread).await;
    let store = &fixture.facade;
    let mut reminder = event(MessageId::new(), "recover previous work");
    reminder.source = MessageSource::SessionRecovery;
    store.stop_work_for_inputs(&thread, &[]).await.unwrap();
    store.mq_enqueue(&thread, reminder).await.unwrap();
    assert_eq!(
        store.load_session_meta(&thread).await.unwrap().work_state,
        WorkState::Stopped
    );
    store.stop_work_for_inputs(&thread, &[]).await.unwrap();
    assert_eq!(
        store.load_session_meta(&thread).await.unwrap().work_state,
        WorkState::Stopped
    );
}

#[tokio::test]
async fn receive_filter_skips_unselected_drafts_before_limiting_the_page() {
    let fixture = Fixture::new().await;
    fixture.create("mq-receive").await;
    let thread: ThreadId = "mq-receive".to_owned();
    let store = &fixture.facade;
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
