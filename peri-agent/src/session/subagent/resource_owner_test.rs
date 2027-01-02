use crate::agent::async_tasks::TaskManager;
use crate::session::subagent::resource_owner::ParkedChildOwner;

use crate::session::MessageQueue;
use peri_acp_types::session::ExecutionBinding;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};
use peri_acp_types::tasks::TaskManager as _;
use std::sync::Arc;

fn owner(parent: &str, child: &str) -> Arc<ParkedChildOwner> {
    ParkedChildOwner::new(
        child.into(),
        parent.into(),
        Arc::new(TaskManager::new()),
        MessageQueue::new(),
        Some(crate::session::test_resources::mock::MockSessionResources::new()),
        None,
    )
}

fn execution() -> ExecutionBinding {
    ExecutionBinding {
        turn_id: Default::default(),
        attempt_id: Default::default(),
    }
}

#[tokio::test]
async fn test_owner_retains_resources_without_computation() {
    let root = Arc::new(TaskManager::new());
    let child = owner("root", "child");
    let weak = Arc::downgrade(&child);
    root.register_child_owner(child.clone())
        .expect("the register child owner fixture result is required for this assertion");
    let permit = child
        .acquire(execution())
        .expect("the acquire fixture result is required for this assertion");
    assert!(child.check_resume().unwrap_err().contains("active"));
    permit.finish(Ok(()));
    drop(child);
    let retained = root
        .child_owner("child")
        .expect("the child owner fixture result is required for this assertion");
    assert!(weak.upgrade().is_some(), "资源不能随计算释放");
    assert!(
        root.child_owner("unrelated").is_none(),
        "不能越过可信子树寻址"
    );
    retained
        .check_resume()
        .expect("the check resume fixture result is required for this assertion");
    retained
        .close()
        .await
        .expect("the close fixture result is required for this assertion");
    assert!(retained
        .acquire(execution())
        .expect_err(
            "test_owner_retains_resources_without_computation must reject the invalid fixture"
        )
        .contains("closing"));
}

#[tokio::test]
async fn test_abandoned_execution_blocks_resume_without_cancelling_resources() {
    let child = owner("root", "child");
    let permit = child
        .acquire(execution())
        .expect("the acquire fixture result is required for this assertion");
    drop(permit);
    assert!(child
        .failure()
        .expect("the failure fixture result is required for this assertion")
        .contains("without terminal settlement"));
    assert!(child
        .acquire(execution())
        .expect_err("test_abandoned_execution_blocks_resume_without_cancelling_resources must reject the invalid fixture")
        .contains("unconfirmed"));
    assert!(
        !child.manager.session_close_settled(),
        "异常退出不得隐式关闭任务 scope"
    );
}

#[tokio::test]
async fn test_nested_owner_lookup_and_closing_host_rejection() {
    let root = Arc::new(TaskManager::new());
    let child = owner("root", "child");
    let nested = owner("child", "nested");
    child
        .manager
        .register_child_owner(nested.clone())
        .expect("the register child owner fixture result is required for this assertion");
    root.register_child_owner(child)
        .expect("the register child owner fixture result is required for this assertion");
    assert!(Arc::ptr_eq(
        &root
            .child_owner("nested")
            .expect("the child owner fixture result is required for this assertion"),
        &nested
    ));
    root.begin_session_close();
    assert!(root
        .register_child_owner(owner("root", "new"))
        .unwrap_err()
        .contains("closing"));
}

#[tokio::test]
async fn test_handoff_commit_reuses_frozen_execution_snapshot() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    let session = crate::session::Session::new(
        Arc::from("/tmp"),
        crate::session::FrozenContext::builder().build(),
        Some("child".into()),
    );
    *session.transcript().write() = crate::session::MessageTranscript::new()
        .with_persistence(resources.clone(), "child".into());
    let owner = ParkedChildOwner::new(
        "child".into(),
        "root".into(),
        Arc::new(TaskManager::new()),
        session.queue().clone(),
        Some(resources.clone()),
        None,
    );
    let context = crate::agent::stages::StageContext::builder(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    )
    .build();
    let permit = owner
        .acquire(context.session.turn.execution_binding())
        .expect("the acquire fixture result is required for this assertion");
    let first = crate::agent::async_tasks::handoff::commit_child_handoff(
        &context.session,
        &owner,
        crate::session::subagent::types::ChildHandoffReason::SettlementDeadline,
        vec![],
        vec![],
    )
    .await
    .expect("the commit child handoff fixture result is required for this assertion");
    let second = crate::agent::async_tasks::handoff::commit_child_handoff(
        &context.session,
        &owner,
        crate::session::subagent::types::ChildHandoffReason::SettlementDeadline,
        vec![],
        vec![],
    )
    .await
    .expect("the commit child handoff fixture result is required for this assertion");
    assert_eq!(first.canonical_message_id, second.canonical_message_id);
    assert_eq!(resources.payloads().len(), 1, "重复提交不得产生第二条交接");
    permit.finish(Ok(()));
}

#[tokio::test]
async fn test_close_settles_terminal_and_records_retained_input() {
    let test = crate::session::test_resources::TestSession::open().await;
    let child_id = test.thread_id();
    let resources = test.resources();
    let child = ParkedChildOwner::new(
        child_id.clone(),
        "root".into(),
        Arc::new(TaskManager::new()),
        // 与生产同形：收件箱绑定同一份存储与 thread，结算才能在同一处删除 MQ 行。
        MessageQueue::bind(resources.clone(), child_id.clone()),
        Some(resources.clone()),
        None,
    );
    let terminal_id = peri_acp_types::messages::MessageId::new();
    let terminal = crate::session::producer_reminders::trusted_reminder(
        ReminderCategory::Task,
        "subagent_task_lifecycle",
        "terminal_result",
        ReminderSeverity::Info,
        ReminderDelivery::Required,
        "terminal result".into(),
        None,
        serde_json::json!({}),
    );
    child
        .queue
        .enqueue(
            crate::session::QueuedMessage::system_reminder_with_delivery_id(
                crate::session::MessageKind::Defer,
                crate::session::MessageSource::SystemInjected,
                terminal,
                terminal_id,
            ),
        )
        .await
        .expect("the enqueue fixture result is required for this assertion");
    child
        .queue
        .enqueue(crate::session::QueuedMessage::prompt(
            crate::session::MessageSource::UserInput,
            crate::messages::BaseMessage::human("追加输入"),
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    child
        .close()
        .await
        .expect("the close fixture result is required for this assertion");
    assert!(
        !child
            .queue
            .has_required()
            .await
            .expect("the has required fixture result is required for this assertion"),
        "已结算输入不得残留 Required"
    );
    let payloads = resources
        .load_session_history(&child_id)
        .await
        .expect("the load session history fixture result is required for this assertion");
    assert_eq!(payloads.len(), 2, "终态按原 ID 落库，未处理输入单独记录");
    assert!(payloads.iter().any(|payload| {
        matches!(payload, PersistedPayload::SystemReminder { reminder, .. }
            if reminder.as_reminder().kind == "terminal_result")
    }));
    assert!(payloads.iter().any(|payload| {
        matches!(payload, PersistedPayload::SystemReminder { reminder, .. }
            if reminder.as_reminder().kind == "child_retained_input_unprocessed")
    }));
}

/// [回归] close 的结算在真实 SQLite 上整批回滚：第二步（未处理输入汇总提醒）
/// 与历史里同 ID 的条目冲突时，第一步已写的终态提醒也必须撤销，MQ 行原样保留。
///
/// 旧实现「先写提醒、再删 MQ」分两次提交，失败后第一步已落库。
#[tokio::test]
async fn test_close_rolls_back_retained_settlement_on_sqlite() {
    let session = crate::session::test_resources::TestSession::open().await;
    let child_id = session.thread_id();
    let resources = session.resources();
    let queue = session.queue();

    let terminal_id = peri_acp_types::messages::MessageId::new();
    let terminal = crate::session::producer_reminders::trusted_reminder(
        ReminderCategory::Task,
        "subagent_task_lifecycle",
        "terminal_result",
        ReminderSeverity::Info,
        ReminderDelivery::Required,
        "terminal result".into(),
        None,
        serde_json::json!({}),
    );
    queue
        .push_async(
            crate::session::QueuedMessage::system_reminder_with_delivery_id(
                crate::session::MessageKind::Defer,
                crate::session::MessageSource::SystemInjected,
                terminal,
                terminal_id,
            ),
        )
        .await;
    let pending = crate::session::QueuedMessage::prompt(
        crate::session::MessageSource::UserInput,
        crate::messages::BaseMessage::human("追加输入"),
    );
    // 汇总提醒的稳定 ID 与顺序无关：未处理输入永远排在终态提醒之后。
    let unprocessed_id = crate::session::subagent::resource_owner::close_settlement_delivery_id(
        &child_id,
        std::slice::from_ref(&pending),
    );
    queue.push_async(pending).await;

    resources
        .append_history(
            &child_id,
            &[PersistedPayload::Message(
                peri_acp_types::messages::BaseMessage::Human {
                    id: unprocessed_id,
                    content: "already there".into(),
                },
            )],
        )
        .await
        .expect("the append history fixture result is required for this assertion");
    let before = resources
        .load_session_history(&child_id)
        .await
        .expect("the load session history fixture result is required for this assertion");

    let owner = ParkedChildOwner::new(
        child_id.clone(),
        "root".into(),
        Arc::new(TaskManager::new()),
        queue.clone(),
        Some(resources.clone()),
        None,
    );
    let error = owner
        .close()
        .await
        .expect_err("第二步冲突必须让 close 失败");
    assert!(
        error.contains("child MQ settlement failed"),
        "结算失败必须如实上报: {error}"
    );

    let after = resources
        .load_session_history(&child_id)
        .await
        .expect("the load session history fixture result is required for this assertion");
    assert_eq!(after.len(), before.len(), "失败的结算不得留下已写提醒");
    assert!(
        !after
            .iter()
            .any(|payload| matches!(payload, PersistedPayload::SystemReminder { .. })),
        "终态提醒必须随事务回滚"
    );
    assert_eq!(
        queue
            .snapshot()
            .await
            .expect("the snapshot fixture result is required for this assertion")
            .len(),
        2,
        "MQ 行必须原样保留"
    );
}

#[tokio::test]
async fn test_close_without_canonical_port_refuses_to_drop_required_input() {
    let child = ParkedChildOwner::new(
        "child".into(),
        "root".into(),
        Arc::new(TaskManager::new()),
        MessageQueue::new(),
        None,
        None,
    );
    child.queue.push_sync(crate::session::QueuedMessage::prompt(
        crate::session::MessageSource::UserInput,
        crate::messages::BaseMessage::human("追加输入"),
    ));
    assert!(child.close().await.unwrap_err().contains("canonical"));
    assert!(
        child.queue.has_required_sync(),
        "缺 canonical 能力时不得清空"
    );
}

#[tokio::test]
async fn late_child_inherits_the_host_lease_through_cancel_and_cleanup() {
    let root = Arc::new(TaskManager::new());
    let lease: Arc<dyn Send + Sync> = Arc::new(());
    let retained = Arc::downgrade(&lease);
    root.retain_task_host(&lease);
    let child = owner("root", "late");
    root.register_child_owner(child.clone()).unwrap();
    let ticket = child
        .manager
        .register(peri_acp_types::tasks::BgTaskRegistration {
            task_id: "late-shell".into(),
            kind: peri_acp_types::tasks::BgTaskKind::Shell,
            summary: "late shell".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        })
        .unwrap();
    drop(lease);
    child.manager.cancel_async("late-shell").await.unwrap();
    child.manager.registry().confirm_external_stopped(&ticket);
    assert!(
        retained.upgrade().is_some(),
        "the result still needs delivery"
    );
    child.manager.finalize_bg_shell(
        None,
        ticket,
        "late shell".into(),
        false,
        "cancelled".into(),
        0,
        false,
        None,
    );
    assert!(retained.upgrade().is_none());
    assert!(!root.requires_live_host());
}

/// root 可在真实三层 owner 树中查询、取消、关闭任意后代资源。
#[tokio::test]
async fn test_root_queries_cancels_and_closes_nested_owner_tree() {
    let root = Arc::new(TaskManager::new());
    let b_manager = Arc::new(TaskManager::new());
    let c_manager = Arc::new(TaskManager::new());
    let b = ParkedChildOwner::new(
        "b".into(),
        "root".into(),
        b_manager.clone(),
        MessageQueue::new(),
        Some(crate::session::test_resources::mock::MockSessionResources::new()),
        None,
    );
    let c = ParkedChildOwner::new(
        "c".into(),
        "b".into(),
        c_manager.clone(),
        MessageQueue::new(),
        Some(crate::session::test_resources::mock::MockSessionResources::new()),
        None,
    );
    b_manager
        .register_child_owner(c.clone())
        .expect("the register child owner fixture result is required for this assertion");
    root.register_child_owner(b.clone())
        .expect("the register child owner fixture result is required for this assertion");
    let ticket = c_manager
        .register(peri_acp_types::tasks::BgTaskRegistration {
            task_id: "c-shell".into(),
            kind: peri_acp_types::tasks::BgTaskKind::Shell,
            summary: "nested shell".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        })
        .expect("the register fixture result is required for this assertion");
    assert!(Arc::ptr_eq(
        &root
            .child_owner("c")
            .expect("the child owner fixture result is required for this assertion"),
        &c
    ));
    let c_from_root = root
        .child_task_manager("c")
        .expect("the child task manager fixture result is required for this assertion");
    assert_eq!(c_from_root.active_count(), 1);
    assert!(c_from_root.expects_delivery());
    assert_eq!(root.active_count_including_children(), 1);
    assert!(root.requires_live_host());
    assert!(!root.expects_delivery(), "已停驻的后代只向原队列回报");
    let lease: Arc<dyn Send + Sync> = Arc::new(());
    let retained = Arc::downgrade(&lease);
    root.retain_task_host(&lease);
    drop(lease);
    c_from_root
        .cancel_async("c-shell")
        .await
        .expect("the cancel async fixture result is required for this assertion");
    assert_eq!(c_manager.active_count(), 0);
    assert_eq!(root.active_count_including_children(), 0);
    assert!(root.requires_live_host(), "取消后还要等后代任务清理");
    // 模拟执行环境确认 kill 已生效；真实 ShellExecutor 由完成回调确认。
    c_manager.registry().confirm_external_stopped(&ticket);
    assert!(root.requires_live_host(), "清理后还要等待原结果交付");
    assert!(retained.upgrade().is_some());
    let old_ticket = ticket.clone();
    c_manager.finalize_bg_shell(
        None,
        ticket,
        "nested shell".into(),
        false,
        "cancelled".into(),
        0,
        false,
        None,
    );
    assert!(!root.requires_live_host());
    assert!(old_ticket.is_settled());
    assert!(retained.upgrade().is_none(), "留存回执不能让宿主常驻");
    let enqueue = c.queue.begin_detached_enqueue();
    assert!(root.requires_live_host(), "子队列的在途投递仍需要接收者");
    drop(enqueue);
    assert!(!root.requires_live_host());
    root.close_child_resources()
        .await
        .expect("the close child resources fixture result is required for this assertion");
    assert!(root.child_owner("b").is_none());
    assert!(root.child_owner("c").is_none());
}

use crate::messages::BaseMessage;
use crate::session::{FrozenContext, MessageTranscript, Session};

#[tokio::test]
async fn test_unconfirmed_failure_and_pending_receipt_count_as_obligations() {
    let child = owner("root", "child");
    let permit = child
        .acquire(execution())
        .expect("the acquire fixture result is required for this assertion");
    permit.finish(Err("handoff persistence failed".into()));
    assert!(child.has_unsettled_obligations_sync());
    assert!(child.check_resume().is_err());
    assert!(child
        .acquire(execution())
        .expect_err("test_unconfirmed_failure_and_pending_receipt_count_as_obligations must reject the invalid fixture")
        .contains("unconfirmed"));

    let child = owner("root", "child");
    let binding = execution();
    let permit = child
        .acquire(binding.clone())
        .expect("the acquire fixture result is required for this assertion");
    let receipt = crate::session::subagent::types::ChildHandoffReceipt {
        child_thread_id: "child".into(),
        execution: binding,
        owner_session_id: "child".into(),
        reason: crate::session::subagent::types::ChildHandoffReason::SettlementDeadline,
        tasks: Vec::new(),
        message_ids: Vec::new(),
        message_sequences: Vec::new(),
        unprocessed_tool_calls: Vec::new(),
        canonical_message_id: peri_acp_types::messages::MessageId::new(),
    };
    child
        .freeze_receipt(receipt)
        .expect("the freeze receipt fixture result is required for this assertion");
    permit.finish(Ok(()));
    assert!(child.has_unsettled_obligations_sync());
    let error = child.acquire(execution()).expect_err("test_unconfirmed_failure_and_pending_receipt_count_as_obligations must reject the invalid fixture");
    assert!(
        error.contains("unconfirmed") || error.contains("pending"),
        "{error}"
    );
    assert!(child.close().await.unwrap_err().contains("unconfirmed"));
}

#[tokio::test]
async fn test_close_with_unconfirmed_history_flush_keeps_owner() {
    let manager = Arc::new(TaskManager::new());
    let parent = Arc::new(TaskManager::new());
    let session = Session::new(
        Arc::from("/tmp"),
        FrozenContext::builder().build(),
        Some("child".into()),
    );
    let store = crate::session::test_resources::mock::MockSessionResources::new();
    *session.transcript().write() =
        MessageTranscript::new().with_persistence(store.clone(), "child".into());
    let owner = ParkedChildOwner::new(
        "child".into(),
        "root".into(),
        manager.clone(),
        session.queue().clone(),
        Some(store.clone()),
        None,
    );
    owner.set_writer(session.transcript().read().persist_tx_handle());
    parent
        .register_child_owner(owner.clone())
        .expect("the register child owner fixture result is required for this assertion");
    store.restrict_to_history_read_only();
    session
        .transcript()
        .write()
        .append(BaseMessage::human("unflushed history"));
    let error = owner.close().await.unwrap_err();
    assert!(
        error.contains("persistence unconfirmed"),
        "真实 barrier 失败必须 Incomplete: {error}"
    );
    assert!(owner.failure().is_some());
    assert!(
        parent.child_owner("child").is_some(),
        "失败时不得释放 owner/binding"
    );
}

#[tokio::test]
async fn test_close_rejects_active_execution_until_it_ends() {
    let child = owner("root", "child");
    let permit = child
        .acquire(execution())
        .expect("the acquire fixture result is required for this assertion");
    assert!(child.close().await.unwrap_err().contains("active"));
    permit.finish(Ok(()));
    child
        .close()
        .await
        .expect("the close fixture result is required for this assertion");
}

/// [回归测试] prepare 与 acquire 共用锁内准入，未确认 receipt 不能被清除。
#[tokio::test]
async fn test_prepare_resume_preserves_exclusion_and_pending_handoff() {
    let child = owner("root", "child");
    let preparation = child
        .prepare_resume()
        .expect("the prepare resume fixture result is required for this assertion");
    assert!(child.prepare_resume().expect_err("test_prepare_resume_preserves_exclusion_and_pending_handoff must reject the invalid fixture").contains("preparing"));
    assert!(child
        .acquire(execution())
        .expect_err("test_prepare_resume_preserves_exclusion_and_pending_handoff must reject the invalid fixture")
        .contains("preparing"));
    drop(preparation);
    let binding = execution();
    let permit = child
        .acquire(binding.clone())
        .expect("the acquire fixture result is required for this assertion");
    assert!(child.prepare_resume().expect_err("test_prepare_resume_preserves_exclusion_and_pending_handoff must reject the invalid fixture").contains("active"));
    child
        .freeze_receipt(crate::session::subagent::types::ChildHandoffReceipt {
            child_thread_id: "child".into(),
            execution: binding,
            owner_session_id: "child".into(),
            reason: crate::session::subagent::types::ChildHandoffReason::ExecutionFailed,
            tasks: Vec::new(),
            message_ids: Vec::new(),
            message_sequences: Vec::new(),
            unprocessed_tool_calls: Vec::new(),
            canonical_message_id: peri_acp_types::messages::MessageId::new(),
        })
        .expect("the freeze receipt fixture result is required for this assertion");
    permit.finish(Ok(()));
    assert!(child
        .prepare_resume()
        .expect_err("test_prepare_resume_preserves_exclusion_and_pending_handoff must reject the invalid fixture")
        .contains("handoff is unconfirmed"));
    assert!(child.pending_receipt().is_some());
    child
        .begin_close()
        .expect("the begin close fixture result is required for this assertion");
    assert!(child.prepare_resume().expect_err("test_prepare_resume_preserves_exclusion_and_pending_handoff must reject the invalid fixture").contains("closing"));
}

/// [回归测试] 并发准备必须只有一个持有 permit，不能先检查后加锁。
#[tokio::test]
async fn test_concurrent_prepare_resume_allows_only_one_permit() {
    let child = owner("root", "child");
    let start = Arc::new(std::sync::Barrier::new(3));
    let finish = Arc::new(std::sync::Barrier::new(3));
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let child = child.clone();
            let start = start.clone();
            let finish = finish.clone();
            std::thread::spawn(move || {
                start.wait();
                let result = child.prepare_resume();
                let granted = result.is_ok();
                finish.wait();
                granted
            })
        })
        .collect();
    start.wait();
    finish.wait();
    let granted = workers
        .into_iter()
        .map(|worker| {
            worker
                .join()
                .expect("worker join test worker must complete without panicking")
        })
        .filter(|granted| *granted)
        .count();
    assert_eq!(granted, 1);
    child
        .prepare_resume()
        .expect("the prepare resume fixture result is required for this assertion");
}

// ─── 关闭结算入队闸门 ────────────────────────────────────────────────────────

/// [回归] close 完成资源排空、进入消息结算后，迟到入队必须被拒绝；关闭前
/// 已接纳的消息按既有 settlement 写入历史，MQ 不留下无人消费的行。
#[tokio::test]
async fn late_enqueue_during_close_settlement_is_rejected_without_orphan_rows() {
    use peri_acp_types::session::{MessageSource, QueueClosed};

    let session = crate::session::test_resources::TestSession::open().await;
    let resources = session.resources();
    let child_id = session.create_child(&session.thread_id()).await;
    let child = ParkedChildOwner::new(
        child_id.clone(),
        session.thread_id().to_string(),
        Arc::new(TaskManager::new()),
        MessageQueue::bind(resources.clone(), child_id.clone()),
        Some(resources.clone()),
        None,
    );
    child
        .queue
        .enqueue(crate::session::QueuedMessage::prompt(
            MessageSource::UserInput,
            crate::messages::BaseMessage::human("关闭前输入"),
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");

    let (entered, release) = child.gate_next_close_settlement();
    let closing = {
        let child = child.clone();
        tokio::spawn(async move { child.close().await })
    };
    entered
        .await
        .expect("the entered fixture result is required for this assertion");
    assert!(
        child.queue.is_admission_closed(),
        "结算读取前必须已关闭入队闸门"
    );

    let error = child
        .queue
        .enqueue(crate::session::QueuedMessage::prompt(
            MessageSource::UserInput,
            crate::messages::BaseMessage::human("关闭后迟到输入"),
        ))
        .await
        .unwrap_err();
    assert!(
        error.downcast_ref::<QueueClosed>().is_some(),
        "迟到入队必须被明确拒绝: {error}"
    );

    release
        .send(())
        .expect("release send test receiver must remain available for this delivery");
    closing.await.expect("the closing fixture result is required for this assertion").expect("late enqueue during close settlement is rejected without orphan rows: the completed fixture operation must provide its result payload");
    assert!(
        child
            .queue
            .query(Default::default())
            .await
            .expect("the default fixture result is required for this assertion")
            .is_empty(),
        "结算后不得留下无人消费的 MQ 行"
    );
    let history = resources
        .load_session_history(&child_id)
        .await
        .expect("the load session history fixture result is required for this assertion");
    assert!(
        history.iter().any(|payload| matches!(
            payload,
            PersistedPayload::SystemReminder { reminder, .. }
                if reminder.as_reminder().kind == "child_retained_input_unprocessed"
        )),
        "关闭前未处理输入必须按既有 settlement 写入历史"
    );
}

/// 关闭完成后原门面持续拒绝；同一 thread 的新 bind（resume 新 owner 路径）
/// 重新开放入队。
#[tokio::test]
async fn closed_owner_queue_rejects_after_close_and_a_new_binding_reopens() {
    use peri_acp_types::session::{MessageSource, MqEnqueueDisposition, QueueClosed};

    let session = crate::session::test_resources::TestSession::open().await;
    let resources = session.resources();
    let child_id = session.create_child(&session.thread_id()).await;
    let child = ParkedChildOwner::new(
        child_id.clone(),
        session.thread_id().to_string(),
        Arc::new(TaskManager::new()),
        MessageQueue::bind(resources.clone(), child_id.clone()),
        Some(resources.clone()),
        None,
    );
    child
        .close()
        .await
        .expect("the close fixture result is required for this assertion");

    assert!(child.queue.is_admission_closed());
    let error = child
        .queue
        .enqueue(crate::session::QueuedMessage::prompt(
            MessageSource::UserInput,
            crate::messages::BaseMessage::human("关闭后输入"),
        ))
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<QueueClosed>().is_some(), "{error}");

    let reopened = MessageQueue::bind(resources, child_id);
    assert!(!reopened.is_admission_closed());
    let outcome = reopened
        .enqueue(crate::session::QueuedMessage::prompt(
            MessageSource::UserInput,
            crate::messages::BaseMessage::human("resume 输入"),
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    assert_eq!(outcome.disposition, MqEnqueueDisposition::Inserted);
}

/// 并发 close/enqueue：成功写入的行都被结算，关闸后的入队被拒绝；结束后
/// MQ 为空，没有无人消费的残留行。
#[tokio::test]
async fn concurrent_close_and_enqueue_leave_no_unconsumed_rows() {
    use peri_acp_types::session::{MessageSource, QueueClosed};

    let session = crate::session::test_resources::TestSession::open().await;
    let resources = session.resources();
    let child_id = session.create_child(&session.thread_id()).await;
    let child = ParkedChildOwner::new(
        child_id.clone(),
        session.thread_id().to_string(),
        Arc::new(TaskManager::new()),
        MessageQueue::bind(resources.clone(), child_id.clone()),
        Some(resources.clone()),
        None,
    );

    let mut workers = tokio::task::JoinSet::new();
    for index in 0..16 {
        let queue = child.queue.clone();
        workers.spawn(async move {
            queue
                .enqueue(crate::session::QueuedMessage::prompt(
                    MessageSource::UserInput,
                    crate::messages::BaseMessage::human(format!("并发输入 {index}")),
                ))
                .await
        });
    }
    let closing = {
        let child = child.clone();
        tokio::spawn(async move { child.close().await })
    };
    while let Some(result) = workers.join_next().await {
        if let Err(error) =
            result.expect("the result fixture result is required for this assertion")
        {
            assert!(
                error.downcast_ref::<QueueClosed>().is_some(),
                "只有关闸拒绝可以出现在 close 期间: {error}"
            );
        }
    }
    closing.await.expect("the closing fixture result is required for this assertion").expect("concurrent close and enqueue leave no unconsumed rows: the completed fixture operation must provide its result payload");
    assert!(
        child
            .queue
            .query(Default::default())
            .await
            .expect("the default fixture result is required for this assertion")
            .is_empty(),
        "并发 close/enqueue 后不得留下无人消费的 MQ 行"
    );
}

/// [回归] 优雅退出复用的 `close_child_resources` 必须结算 dormant child 的
/// passive Info（git_watch 类）行：不直接清空 MQ，按未处理输入规则写入历史。
#[tokio::test]
async fn close_child_resources_settles_dormant_passive_rows() {
    use peri_acp_types::session::{MessageKind, MessageSource};

    let session = crate::session::test_resources::TestSession::open().await;
    let resources = session.resources();
    let child_id = session.create_child(&session.thread_id()).await;
    let root = Arc::new(TaskManager::new());
    let child = ParkedChildOwner::new(
        child_id.clone(),
        session.thread_id().to_string(),
        Arc::new(TaskManager::new()),
        MessageQueue::bind(resources.clone(), child_id.clone()),
        Some(resources.clone()),
        None,
    );
    root.register_child_owner(child.clone())
        .expect("the register child owner fixture result is required for this assertion");

    let reminder = crate::session::producer_reminders::trusted_reminder(
        ReminderCategory::Diagnostic,
        "git_watch",
        "repository_ref_changed",
        ReminderSeverity::Info,
        ReminderDelivery::Configurable,
        "branch moved".into(),
        None,
        serde_json::json!({}),
    );
    child
        .queue
        .enqueue(crate::session::QueuedMessage::system_reminder(
            MessageKind::Info,
            MessageSource::McpNotification,
            reminder,
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    assert!(
        !child
            .queue
            .has_required()
            .await
            .expect("the has required fixture result is required for this assertion"),
        "passive Info 不是 Required，不得阻塞关闭"
    );

    root.close_child_resources()
        .await
        .expect("the close child resources fixture result is required for this assertion");

    assert!(root.child_owner(&child_id).is_none(), "owner 必须释放");
    assert!(
        child
            .queue
            .query(Default::default())
            .await
            .expect("the default fixture result is required for this assertion")
            .is_empty(),
        "dormant child 的 passive 行不得残留"
    );
    let history = resources
        .load_session_history(&child_id)
        .await
        .expect("the load session history fixture result is required for this assertion");
    assert!(
        history.iter().any(|payload| matches!(
            payload,
            PersistedPayload::SystemReminder { reminder, .. }
                if reminder.as_reminder().kind == "repository_ref_changed"
                    && reminder.as_reminder().source.0 == "git_watch"
        )),
        "passive 行必须按既有 delivery 规则写入 child 历史: {history:?}"
    );
}
