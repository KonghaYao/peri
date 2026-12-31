use crate::agent::async_tasks::manager::TaskManager;
use crate::agent::async_tasks::registry::BackgroundRegistryError;
use crate::agent::async_tasks::registry::BackgroundTaskRegistry;
use crate::agent::events::BackgroundTaskResult;
use peri_acp_types::system_reminder::MAX_REMINDER_BODY_BYTES;
use peri_acp_types::tasks::BgTaskKind;
use peri_acp_types::tasks::ExternalTaskOwner;
use peri_acp_types::tasks::ExternalTaskRegistration;
use peri_acp_types::tasks::TaskSnapshot;
use peri_acp_types::tasks::{
    ExternalNotifyFn, TaskManager as TaskManagerPort, TaskRegistrationTicket,
};
use std::sync::Arc;

fn make_result() -> BackgroundTaskResult {
    BackgroundTaskResult {
        task_id: "owner-task".into(),
        agent_name: "mcp".into(),
        prompt_summary: "task".into(),
        success: true,
        output: "done".into(),
        tool_calls_count: 0,
        duration_ms: 0,
        timed_out: false,
        child_thread_id: None,
        subagent_failure: None,
        shell_output: None,
    }
}

fn ok_notify() -> ExternalNotifyFn {
    Arc::new(|_, _| Box::pin(async { Ok(()) }))
}

fn make_registration(on_terminal: ExternalNotifyFn) -> ExternalTaskRegistration {
    ExternalTaskRegistration {
        session_id: "session".into(),
        initiator_session_id: Some("session".into()),
        owner_identity: "owner".into(),
        owner: ExternalTaskOwner::mcp("fixture", "owner-task"),
        kind: BgTaskKind::Mcp,
        summary: "task".into(),
        started_at: Some("2026-01-01T00:00:00Z".into()),
        cancel: Arc::new(|| Box::pin(async { Ok(()) })),
        on_terminal,
    }
}

async fn reconcile_terminal(
    manager: &TaskManager,
    ticket: &TaskRegistrationTicket,
    request: ExternalTaskRegistration,
    transition: &str,
    result: BackgroundTaskResult,
) -> Result<bool, String> {
    manager
        .refresh_external(ticket, request)
        .map_err(|error| error.to_string())?;
    manager.settle_external(ticket, transition, result).await
}

#[tokio::test]
async fn continuation_monitor_inherits_the_waiting_turn_lease_until_settlement() {
    let manager = TaskManager::new();
    let first = manager
        .register_external(make_registration(ok_notify()))
        .unwrap();
    let turn: Arc<dyn Send + Sync> = Arc::new(());
    let retained = Arc::downgrade(&turn);
    manager.retain_task_host(&turn);
    assert!(manager
        .settle_external(&first, "first", make_result())
        .await
        .unwrap());
    assert!(first.is_settled());
    assert!(!manager.requires_live_host());
    assert_eq!(retained.strong_count(), 1, "only the waiting Turn remains");

    // The continuation runs in ACP without another Swarm TurnJob handoff.
    let mut request = make_registration(ok_notify());
    request.owner = ExternalTaskOwner::monitor("follow-up");
    let monitor = manager.register_external(request).unwrap();
    assert!(!manager.expects_delivery());
    drop(turn);
    assert!(
        retained.upgrade().is_some(),
        "the Monitor still needs this host"
    );
    assert!(manager
        .settle_external(&monitor, "last", make_result())
        .await
        .unwrap());
    assert!(monitor.is_settled());
    assert!(
        retained.upgrade().is_none(),
        "settled tickets cannot pin the host"
    );
}

#[tokio::test]
async fn live_monitor_retains_host_but_only_its_delivery_holds_the_turn() {
    let manager = TaskManager::new();
    let release = Arc::new(tokio::sync::Notify::new());
    let mut request = make_registration(paused_notify(
        Arc::new(tokio::sync::Notify::new()),
        Arc::clone(&release),
    ));
    request.owner = ExternalTaskOwner::monitor("monitor-server-7");
    let ticket = manager.register_external(request).expect("start monitor");
    assert!(manager.requires_live_host());
    assert!(!manager.expects_delivery());
    assert!(manager.mark_external_lost(ticket.task_id()));
    assert!(manager.requires_live_host());
    assert!(!manager.expects_delivery(), "暂时失联不会产生终态消息");
    assert!(manager.mark_external_running(ticket.task_id()));
    assert!(!manager.expects_delivery());

    let delivery = manager.settle_external(&ticket, "terminal", make_result());
    tokio::pin!(delivery);
    assert!(futures::poll!(&mut delivery).is_pending());
    assert!(manager.expects_delivery(), "terminal delivery has started");
    release.notify_one();
    assert!(delivery.await.expect("accept monitor result"));
    assert!(!manager.expects_delivery());
    assert!(!manager.requires_live_host());
}

#[tokio::test]
async fn monitor_terminal_retry_holds_the_turn_for_live_and_recovered_tasks() {
    for recovered in [false, true] {
        let manager = TaskManager::new();
        let mut request = make_registration(Arc::new(|_, _| {
            Box::pin(async { Err("delivery rejected".into()) })
        }));
        request.owner = ExternalTaskOwner::monitor("monitor-retry");
        let ticket = if recovered {
            manager.register_external_terminal(request)
        } else {
            manager.register_external(request)
        }
        .expect("register monitor");
        assert_eq!(manager.expects_delivery(), recovered);
        assert_eq!(
            manager
                .settle_external(&ticket, "terminal", make_result())
                .await,
            Err("delivery rejected".into())
        );
        assert!(manager.expects_delivery(), "重试期间仍有未投递的终态");
        assert!(manager.requires_live_host());

        let mut retry = make_registration(ok_notify());
        retry.owner = ExternalTaskOwner::monitor("monitor-retry");
        assert!(
            reconcile_terminal(&manager, &ticket, retry, "terminal", make_result())
                .await
                .expect("retry terminal delivery")
        );
        assert!(!manager.expects_delivery());
        assert!(!manager.requires_live_host());
    }
}

/// F-COMPACT-002：handled monitor_read nextSeq advances the live owner cursor.
#[test]
fn update_monitor_after_seq_writes_handled_page_cursor() {
    let manager = TaskManager::new();
    let mut registration = make_registration(ok_notify());
    registration.owner = ExternalTaskOwner::monitor("monitor-server-7");
    registration.kind = BgTaskKind::Mcp;
    let ticket = manager
        .register_external(registration)
        .expect("monitor registration must succeed");
    let revision_before = TaskManagerPort::snapshot(&manager).revision;

    assert!(
        manager.update_monitor_after_seq("monitor-server-7", 42),
        "matching monitor owner must update"
    );
    assert!(
        !manager.update_monitor_after_seq("monitor-other", 99),
        "unrelated monitor ids must not match"
    );
    assert!(
        !manager.update_monitor_after_seq("monitor-server-7", 40),
        "lower nextSeq must not rewind the cursor"
    );
    assert!(
        !manager.update_monitor_after_seq("monitor-server-7", 42),
        "equal nextSeq is a no-op"
    );
    assert!(
        manager.update_monitor_after_seq("monitor-server-7", 50),
        "higher nextSeq must advance"
    );

    let snapshot: TaskSnapshot = TaskManagerPort::snapshot(&manager);
    assert_eq!(
        snapshot.revision, revision_before,
        "cursor-only writes must not bump revision (avoids false ADVANCED_SNAPSHOT_NOTE / ACP Warning)"
    );
    let owner = snapshot
        .tasks
        .iter()
        .find(|task| task.task_id == ticket.task_id())
        .and_then(|task| task.external_owner.as_ref())
        .expect("owner must remain on the projection");
    match &owner.handle {
        peri_acp_types::tasks::TaskOwnerHandle::Monitor { task_id, after_seq } => {
            assert_eq!(task_id, "monitor-server-7");
            assert_eq!(*after_seq, Some(50));
        }
        other => panic!("expected monitor owner, got {other:?}"),
    }
}

// 回归：未知任务不能以 Ok(false) 让订阅误认为完成投递。
#[tokio::test]
async fn test_missing_external_task_reports_unconfirmed_delivery() {
    let manager = TaskManager::new();
    let other = TaskManager::new();
    let ticket = other
        .register_external(make_registration(ok_notify()))
        .expect("the register external fixture result is required for this assertion");
    let error = manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        BackgroundRegistryError::InvalidRegistration(ticket.task_id().into()).to_string()
    );
    assert!(manager.snapshot().tasks.is_empty());
}

// 回归：竞争中的结算不代表已送达；首个回调失败后仍能重试。
#[tokio::test]
async fn test_competing_external_settlement_does_not_acknowledge_failed_delivery() {
    let manager = Arc::new(TaskManager::new());
    let weak = Arc::downgrade(&manager);
    let receipt = Arc::new(std::sync::OnceLock::<TaskRegistrationTicket>::new());
    let callback_receipt = receipt.clone();
    let request = make_registration(Arc::new(move |result, _| {
        let manager = weak
            .upgrade()
            .expect("the upgrade fixture result is required for this assertion");
        let result = result.clone();
        let ticket = callback_receipt
            .get()
            .expect("callback receipt get fixture must contain the requested entry")
            .clone();
        Box::pin(async move {
            let error = manager
                .settle_external(&ticket, "terminal", result.clone())
                .await
                .unwrap_err();
            assert!(error.contains("settlement is still pending"), "{error}");
            Err("提交失败".into())
        })
    }));
    let ticket = manager
        .register_external(request)
        .expect("the register external fixture result is required for this assertion");
    receipt
        .set(ticket.clone())
        .expect("the set fixture result is required for this assertion");
    assert_eq!(
        manager
            .settle_external(&ticket, "terminal", make_result())
            .await,
        Err("提交失败".into())
    );
    assert_eq!(manager.active_count(), 1);
    manager
        .refresh_external(&ticket, make_registration(ok_notify()))
        .expect("the refresh external fixture result is required for this assertion");
    assert!(manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
    assert_eq!(manager.active_count(), 0);
    assert!(!manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
    assert_eq!(manager.snapshot().tasks[0].status, "completed");
}

// 回归：恢复遇到正在提交的任务也必须返回待重试，而非报告恢复成功。
#[tokio::test]
async fn test_restoration_preserves_pending_settlement() {
    let manager = TaskManager::new();
    let ticket = manager
        .register_external(make_registration(ok_notify()))
        .expect("the register external fixture result is required for this assertion");
    assert!(manager.registry.claim_completion(&ticket));
    let error = reconcile_terminal(
        &manager,
        &ticket,
        make_registration(ok_notify()),
        "terminal",
        make_result(),
    )
    .await
    .unwrap_err();
    assert!(error.contains("settlement is still pending"), "{error}");
    assert_eq!(manager.active_count(), 1);
    assert_eq!(manager.snapshot().tasks[0].status, "running");
}

// 回归：有界放弃必须产出终态，不能把任务留在 active。
#[tokio::test]
async fn test_abandon_external_settles_with_terminal_record() {
    let manager = TaskManager::new();
    let ticket = manager
        .register_external(make_registration(ok_notify()))
        .expect("the register external fixture result is required for this assertion");
    assert!(manager
        .abandon_external(&ticket, "owner unreachable")
        .await
        .expect("the abandon external fixture result is required for this assertion"));
    assert_eq!(manager.active_count(), 0);
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.tasks[0].status, "failed");
    assert!(!TaskManagerPort::has_unsettled_external(&manager));
}

// 回归：远端 reason 无界时，完整 monitor 提醒正文会超出 64 KiB 校验上限；
// 必须在构造 output 前截断，且保留残余通知与结算。
#[tokio::test]
async fn test_abandon_external_bounds_remote_reason_before_delivery() {
    const MONITOR_PREFIX: &str = "Monitor task monitor-0192f0c4-0000-7000-8000-000000000000.\n";
    let manager = TaskManager::new();
    let captured = Arc::new(std::sync::Mutex::new(None::<String>));
    let sink = Arc::clone(&captured);
    let notify: ExternalNotifyFn = Arc::new(move |result, _| {
        let output = result.output.clone();
        *sink.lock().expect("capture lock must not be poisoned") = Some(output.clone());
        let body_bytes = MONITOR_PREFIX.len() + output.len();
        Box::pin(async move {
            if body_bytes > MAX_REMINDER_BODY_BYTES {
                return Err("system reminder body exceeds limit".to_owned());
            }
            Ok(())
        })
    });
    let ticket = manager
        .register_external(make_registration(notify))
        .expect("the register external fixture result is required for this assertion");

    let reason = "监视器连接已断开".repeat(MAX_REMINDER_BODY_BYTES);
    assert!(manager
        .abandon_external(&ticket, &reason)
        .await
        .expect("a bounded reason must still settle the abandoned task"));

    let output = captured
        .lock()
        .expect("capture lock must not be poisoned")
        .clone()
        .expect("abandonment must deliver one terminal result");
    assert!(
        MONITOR_PREFIX.len() + output.len() <= MAX_REMINDER_BODY_BYTES,
        "the complete monitor reminder body must stay within the limit: {} bytes",
        MONITOR_PREFIX.len() + output.len()
    );
    assert!(
        output.contains("abandoned as unresolved"),
        "the unresolved marker must survive truncation: {output}"
    );
    assert!(
        output.contains("remote side effects are unknown"),
        "the remote side-effects warning must survive truncation: {output}"
    );
    assert_eq!(manager.active_count(), 0);
    assert!(!TaskManagerPort::has_unsettled_external(&manager));
}

fn child_registration(on_terminal: ExternalNotifyFn) -> ExternalTaskRegistration {
    let mut request = make_registration(on_terminal);
    request.initiator_session_id = Some("child-session".into());
    request
}

fn assert_snapshot_unchanged(manager: &TaskManager, before: &TaskSnapshot) {
    assert_eq!(
        serde_json::to_value(manager.snapshot())
            .expect("the snapshot fixture result is required for this assertion"),
        serde_json::to_value(before)
            .expect("to_value must accept this test fixture representation")
    );
}

#[tokio::test]
async fn test_register_external_rejects_conflicting_initiator_before_mutation() {
    let manager = TaskManager::new();
    let original_notify = ok_notify();
    let ticket = manager
        .register_external(child_registration(Arc::clone(&original_notify)))
        .expect("the register external fixture result is required for this assertion");
    let before = manager.snapshot();
    let mut conflict = make_registration(ok_notify());
    conflict.summary = "conflicting metadata".into();
    conflict.started_at = Some("2026-02-01T00:00:00Z".into());
    let error = manager.refresh_external(&ticket, conflict).unwrap_err();
    assert!(matches!(
        error,
        BackgroundRegistryError::ExternalInitiatorConflict {
            task_id: ref rejected_task,
            ref recorded,
            ref requested,
        } if rejected_task == ticket.task_id() && recorded == "child-session" && requested == "session"
    ));
    assert_snapshot_unchanged(&manager, &before);
    assert!(Arc::ptr_eq(
        &manager
            .registry
            .external_notify(ticket.task_id())
            .expect("the task id fixture result is required for this assertion"),
        &original_notify
    ));
    assert!(manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
    assert_eq!(
        manager.snapshot().tasks[0].output_preview.as_deref(),
        Some("done")
    );
}

#[tokio::test]
async fn test_register_external_matching_initiator_refreshes_callbacks() {
    let manager = TaskManager::new();
    let ticket = manager
        .register_external(child_registration(ok_notify()))
        .expect("the register external fixture result is required for this assertion");
    let before = manager.snapshot();
    let replay_notify = ok_notify();
    manager
        .refresh_external(&ticket, child_registration(Arc::clone(&replay_notify)))
        .expect("the refresh external fixture result is required for this assertion");
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    assert_snapshot_unchanged(&manager, &before);
    assert!(Arc::ptr_eq(
        &manager
            .registry
            .external_notify(ticket.task_id())
            .expect("the task id fixture result is required for this assertion"),
        &replay_notify
    ));
}

#[tokio::test]
async fn test_register_external_discovery_preserves_known_child_route() {
    let manager = TaskManager::new();
    let original_notify = ok_notify();
    let ticket = manager
        .register_external(child_registration(Arc::clone(&original_notify)))
        .expect("the register external fixture result is required for this assertion");
    let before = manager.snapshot();
    let mut discovery = make_registration(ok_notify());
    discovery.initiator_session_id = None;
    manager
        .refresh_external(&ticket, discovery)
        .expect("the refresh external fixture result is required for this assertion");
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    assert_snapshot_unchanged(&manager, &before);
    assert!(Arc::ptr_eq(
        &manager
            .registry
            .external_notify(ticket.task_id())
            .expect("the task id fixture result is required for this assertion"),
        &original_notify
    ));
}

#[tokio::test]
async fn test_restore_external_rejects_conflicting_initiator_before_settlement() {
    let manager = TaskManager::new();
    let original_notify = ok_notify();
    let ticket = manager
        .register_external(child_registration(Arc::clone(&original_notify)))
        .expect("the register external fixture result is required for this assertion");
    let before = manager.snapshot();
    let conflicting_notify: ExternalNotifyFn =
        Arc::new(|_, _| panic!("conflicting initiator must not receive a terminal result"));
    let error = reconcile_terminal(
        &manager,
        &ticket,
        make_registration(conflicting_notify),
        "conflicting-terminal",
        make_result(),
    )
    .await
    .unwrap_err();
    assert!(error.contains("initiator conflict"), "{error}");
    assert_snapshot_unchanged(&manager, &before);
    assert!(Arc::ptr_eq(
        &manager
            .registry
            .external_notify(ticket.task_id())
            .expect("the task id fixture result is required for this assertion"),
        &original_notify
    ));
    assert!(manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
}

#[tokio::test]
async fn test_restore_external_matching_initiator_uses_replayed_route() {
    let manager = TaskManager::new();
    let original_notify: ExternalNotifyFn =
        Arc::new(|_, _| panic!("matching initiator replay should refresh the callback"));
    let ticket = manager
        .register_external(child_registration(original_notify))
        .expect("the register external fixture result is required for this assertion");
    let delivered = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let received = Arc::clone(&delivered);
    let replay_notify: ExternalNotifyFn = Arc::new(move |result, _| {
        received.lock().push(result.output.clone());
        Box::pin(async { Ok(()) })
    });
    assert!(reconcile_terminal(
        &manager,
        &ticket,
        child_registration(replay_notify),
        "terminal",
        make_result()
    )
    .await
    .expect("the make result fixture result is required for this assertion"));
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    assert_eq!(*delivered.lock(), vec!["done"]);
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.tasks[0].status, "completed");
    assert_eq!(
        snapshot.tasks[0].initiator_session_id.as_deref(),
        Some("child-session")
    );
}

#[tokio::test]
async fn test_restore_external_discovery_delivers_to_known_child() {
    let manager = TaskManager::new();
    let delivered = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let received = Arc::clone(&delivered);
    let child_notify: ExternalNotifyFn = Arc::new(move |result, _| {
        received.lock().push(result.output.clone());
        Box::pin(async { Ok(()) })
    });
    let ticket = manager
        .register_external(child_registration(child_notify))
        .expect("the register external fixture result is required for this assertion");
    let fallback_notify: ExternalNotifyFn =
        Arc::new(|_, _| panic!("discovery must not reroute a known child's terminal result"));
    let mut discovery = make_registration(fallback_notify);
    discovery.initiator_session_id = None;
    assert!(
        reconcile_terminal(&manager, &ticket, discovery, "terminal", make_result())
            .await
            .expect("the make result fixture result is required for this assertion")
    );
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    assert_eq!(*delivered.lock(), vec!["done"]);
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.tasks[0].status, "completed");
    assert_eq!(
        snapshot.tasks[0].initiator_session_id.as_deref(),
        Some("child-session")
    );
}

#[tokio::test]
async fn test_register_external_rejects_conflict_with_restored_terminal_record() {
    let manager = TaskManager::new();
    let ticket = manager
        .register_external_terminal(child_registration(ok_notify()))
        .expect("the register external terminal fixture result is required for this assertion");
    assert!(manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
    let before = manager.snapshot();
    assert!(matches!(
        manager.refresh_external(&ticket, make_registration(ok_notify())),
        Err(BackgroundRegistryError::ExternalInitiatorConflict { .. })
    ));
    assert_snapshot_unchanged(&manager, &before);
    assert_eq!(manager.active_count(), 0);
}

#[tokio::test]
async fn test_restore_external_rejects_conflict_with_terminal_record() {
    let manager = TaskManager::new();
    let ticket = manager
        .register_external_terminal(child_registration(ok_notify()))
        .expect("the register external terminal fixture result is required for this assertion");
    assert!(manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
    let before = manager.snapshot();
    let mut conflicting_result = make_result();
    conflicting_result.success = false;
    conflicting_result.output = "conflicting result".into();
    let error = reconcile_terminal(
        &manager,
        &ticket,
        make_registration(ok_notify()),
        "other-terminal",
        conflicting_result,
    )
    .await
    .unwrap_err();
    assert!(error.contains("initiator conflict"), "{error}");
    assert_snapshot_unchanged(&manager, &before);
}

#[tokio::test]
async fn test_restore_external_matching_terminal_replay_is_idempotent() {
    let manager = TaskManager::new();
    let ticket = manager
        .register_external_terminal(child_registration(ok_notify()))
        .expect("the register external terminal fixture result is required for this assertion");
    assert!(manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
    let before = manager.snapshot();
    let replay_notify: ExternalNotifyFn =
        Arc::new(|_, _| panic!("terminal replay must not redeliver"));
    assert!(!reconcile_terminal(
        &manager,
        &ticket,
        child_registration(replay_notify),
        "terminal",
        make_result()
    )
    .await
    .expect("the make result fixture result is required for this assertion"));
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    assert_snapshot_unchanged(&manager, &before);
}

fn paused_notify(
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
) -> ExternalNotifyFn {
    Arc::new(move |_, _| {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        Box::pin(async move {
            entered.notify_one();
            release.notified().await;
            Ok(())
        })
    })
}

async fn wait_for_delivery(entered: &tokio::sync::Notify) {
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("cold restore did not enter delivery");
}

#[tokio::test]
async fn test_cold_restore_reserves_initiator_before_concurrent_registration() {
    let manager = Arc::new(TaskManager::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let request = child_registration(paused_notify(Arc::clone(&entered), Arc::clone(&release)));
    let ticket = manager
        .register_external_terminal(request)
        .expect("the register external terminal fixture result is required for this assertion");
    let pending_ticket = ticket.clone();
    let restoring = Arc::clone(&manager);
    let restore = tokio::spawn(async move {
        restoring
            .settle_external(&pending_ticket, "terminal", make_result())
            .await
    });
    wait_for_delivery(&entered).await;
    let before = manager.snapshot();
    let error = manager
        .refresh_external(&ticket, make_registration(ok_notify()))
        .unwrap_err();
    assert!(matches!(
        error,
        BackgroundRegistryError::ExternalInitiatorConflict { .. }
    ));
    assert_snapshot_unchanged(&manager, &before);
    release.notify_one();
    assert!(restore.await.expect("the restore fixture result is required for this assertion").expect("cold restore reserves initiator before concurrent registration: the completed fixture operation must provide its result payload"));
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.tasks.len(), 1);
    assert_eq!(
        snapshot.tasks[0].initiator_session_id.as_deref(),
        Some("child-session")
    );
    assert_eq!(snapshot.tasks[0].status, "completed");
    assert_eq!(snapshot.tasks[0].output_preview.as_deref(), Some("done"));
    assert_eq!(manager.active_count(), 0);
}

#[tokio::test]
async fn test_cold_restore_rejects_concurrent_conflicting_restoration() {
    let manager = Arc::new(TaskManager::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let request = child_registration(paused_notify(Arc::clone(&entered), Arc::clone(&release)));
    let ticket = manager
        .register_external_terminal(request)
        .expect("the register external terminal fixture result is required for this assertion");
    let pending_ticket = ticket.clone();
    let restoring = Arc::clone(&manager);
    let restore = tokio::spawn(async move {
        restoring
            .settle_external(&pending_ticket, "terminal", make_result())
            .await
    });
    wait_for_delivery(&entered).await;
    let before = manager.snapshot();
    let conflict_notify: ExternalNotifyFn =
        Arc::new(|_, _| panic!("conflicting restore must not deliver"));
    let mut conflicting_result = make_result();
    conflicting_result.success = false;
    conflicting_result.output = "wrong result".into();
    let error = reconcile_terminal(
        &manager,
        &ticket,
        make_registration(conflict_notify),
        "conflicting-terminal",
        conflicting_result,
    )
    .await
    .unwrap_err();
    assert!(error.contains("initiator conflict"), "{error}");
    assert_snapshot_unchanged(&manager, &before);
    release.notify_one();
    restore.await.expect("the restore fixture result is required for this assertion").expect("cold restore rejects concurrent conflicting restoration: the completed fixture operation must provide its result payload");
    assert_eq!(
        manager.snapshot().tasks[0].output_preview.as_deref(),
        Some("done")
    );
}

#[tokio::test]
async fn test_cold_restore_matching_and_discovery_replays_preserve_inflight_delivery() {
    let manager = Arc::new(TaskManager::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let original_notify = paused_notify(Arc::clone(&entered), Arc::clone(&release));
    let request = child_registration(Arc::clone(&original_notify));
    let ticket = manager
        .register_external_terminal(request)
        .expect("the register external terminal fixture result is required for this assertion");
    let pending_ticket = ticket.clone();
    let restoring = Arc::clone(&manager);
    let restore = tokio::spawn(async move {
        restoring
            .settle_external(&pending_ticket, "terminal", make_result())
            .await
    });
    wait_for_delivery(&entered).await;
    let before = manager.snapshot();
    manager
        .refresh_external(&ticket, child_registration(ok_notify()))
        .expect("the refresh external fixture result is required for this assertion");
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    let mut discovery = make_registration(ok_notify());
    discovery.initiator_session_id = None;
    manager
        .refresh_external(&ticket, discovery)
        .expect("the refresh external fixture result is required for this assertion");
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    let error = reconcile_terminal(
        &manager,
        &ticket,
        child_registration(ok_notify()),
        "terminal",
        make_result(),
    )
    .await
    .unwrap_err();
    assert!(error.contains("settlement is still pending"), "{error}");
    assert!(Arc::ptr_eq(
        &manager
            .registry
            .external_notify(ticket.task_id())
            .expect("the task id fixture result is required for this assertion"),
        &original_notify
    ));
    assert_snapshot_unchanged(&manager, &before);
    release.notify_one();
    restore.await.expect("the restore fixture result is required for this assertion").expect("cold restore matching and discovery replays preserve inflight delivery: the completed fixture operation must provide its result payload");
    assert_eq!(manager.snapshot().tasks[0].status, "completed");
}

#[tokio::test]
async fn test_cold_restore_delivery_failure_retains_initiator_and_allows_retry() {
    let manager = TaskManager::new();
    let deliveries = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let rejected = Arc::clone(&deliveries);
    let failed_notify: ExternalNotifyFn = Arc::new(move |_, delivery_id| {
        rejected.lock().push(delivery_id);
        Box::pin(async { Err("delivery rejected".into()) })
    });
    let request = child_registration(failed_notify);
    let ticket = manager
        .register_external_terminal(request)
        .expect("the register external terminal fixture result is required for this assertion");
    assert_eq!(
        manager
            .settle_external(&ticket, "terminal", make_result())
            .await,
        Err("delivery rejected".into())
    );
    let before = manager.snapshot();
    assert_eq!(before.tasks[0].status, "pending_delivery");
    assert_eq!(manager.active_count(), 1);
    assert!(matches!(
        manager.refresh_external(&ticket, make_registration(ok_notify())),
        Err(BackgroundRegistryError::ExternalInitiatorConflict { .. })
    ));
    assert_snapshot_unchanged(&manager, &before);
    let accepted = Arc::clone(&deliveries);
    let retry_notify: ExternalNotifyFn = Arc::new(move |_, delivery_id| {
        accepted.lock().push(delivery_id);
        Box::pin(async { Ok(()) })
    });
    assert!(reconcile_terminal(
        &manager,
        &ticket,
        child_registration(retry_notify),
        "terminal",
        make_result()
    )
    .await
    .expect("the make result fixture result is required for this assertion"));
    assert_eq!(manager.snapshot().tasks[0].task_id, ticket.task_id());
    let deliveries = deliveries.lock();
    assert_eq!(deliveries.len(), 2);
    assert_eq!(deliveries[0], deliveries[1]);
    assert_eq!(manager.snapshot().tasks[0].status, "completed");
    assert_eq!(manager.active_count(), 0);
}

#[tokio::test]
async fn test_cold_restore_aborted_delivery_can_retry_without_losing_initiator() {
    let manager = Arc::new(TaskManager::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let request = child_registration(paused_notify(
        Arc::clone(&entered),
        Arc::new(tokio::sync::Notify::new()),
    ));
    let ticket = manager
        .register_external_terminal(request)
        .expect("the register external terminal fixture result is required for this assertion");
    let pending_ticket = ticket.clone();
    let restoring = Arc::clone(&manager);
    let restore = tokio::spawn(async move {
        restoring
            .settle_external(&pending_ticket, "terminal", make_result())
            .await
    });
    wait_for_delivery(&entered).await;
    restore.abort();
    assert!(restore.await.unwrap_err().is_cancelled());
    assert_eq!(manager.snapshot().tasks[0].status, "pending_delivery");
    assert!(matches!(
        manager.refresh_external(&ticket, make_registration(ok_notify())),
        Err(BackgroundRegistryError::ExternalInitiatorConflict { .. })
    ));
    reconcile_terminal(
        &manager,
        &ticket,
        child_registration(ok_notify()),
        "terminal",
        make_result(),
    )
    .await
    .expect("the reconcile terminal fixture result is required for this assertion");
    assert_eq!(manager.snapshot().tasks[0].status, "completed");
}

#[tokio::test]
async fn test_cold_restore_can_reconcile_after_execution_scope_closes() {
    let manager = TaskManager::new();
    manager.registry.scope.close();
    let ticket = manager
        .register_external_terminal(child_registration(ok_notify()))
        .expect("the register external terminal fixture result is required for this assertion");
    assert!(manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
    assert_eq!(manager.snapshot().tasks[0].status, "completed");
    assert_eq!(manager.active_count(), 0);
}

#[tokio::test]
async fn test_cold_restore_is_not_blocked_by_execution_concurrency_limit() {
    let manager = TaskManager::new();
    for task_index in 0..BackgroundTaskRegistry::SHELL_LIMIT {
        let mut running = child_registration(ok_notify());
        running.kind = BgTaskKind::Shell;
        running.owner = ExternalTaskOwner::mcp("fixture", format!("running-{task_index}"));
        manager
            .register_external(running)
            .expect("the register external fixture result is required for this assertion");
    }
    let mut restored = child_registration(ok_notify());
    restored.kind = BgTaskKind::Shell;
    let ticket = manager
        .register_external_terminal(restored)
        .expect("the register external terminal fixture result is required for this assertion");
    assert!(manager
        .settle_external(&ticket, "terminal", make_result())
        .await
        .expect("the settle external fixture result is required for this assertion"));
    let snapshot = manager.snapshot();
    assert_eq!(
        snapshot.tasks.len(),
        BackgroundTaskRegistry::SHELL_LIMIT + 1
    );
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .filter(|task| task.status == "completed")
            .count(),
        1
    );
    assert_eq!(manager.active_count(), BackgroundTaskRegistry::SHELL_LIMIT);
}
