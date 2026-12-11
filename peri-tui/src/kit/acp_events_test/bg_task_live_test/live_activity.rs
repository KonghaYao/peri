//! live/historical 快照的活跃度恢复与水位。

use super::*;

#[test]
#[serial]
fn live_lost_update_hides_activity_until_authoritative_running_snapshot() {
    let _restore = RestoreSnapshotAtoms::empty();
    let mut state = super::make_fold_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::BgTaskStarted(crate::kit::acp_types::BgTaskEntry {
            task_id: "lost-worker".into(),
            kind: "agent".into(),
            summary: "current worker".into(),
            started_at: String::new(),
            pid: None,
            revision: Some(1),
            status: Some("running".into()),
            child_thread_id: None,
        }),
    );
    assert!(BG_DISPLAY.state().read()[0].is_active);
    crate::kit::acp_events::system::handle_bg_task_updated("lost-worker", "lost", Some(2));
    assert!(BG_DISPLAY.state().read().is_empty());
    assert_eq!(
        BG_LIVE_DETAIL.state().read()["lost-worker"].status,
        BgLiveStatus::Unobserved
    );
    assert_eq!(
        crate::kit::atoms::BG_TASKS.state().read()[0]
            .status
            .as_deref(),
        Some("lost"),
        "lost 事实仍需保留在 Tasks 面板列表"
    );
    // 当前 owner 的 running 增量是恢复活动行的权威证据。
    crate::kit::acp_events::system::handle_bg_task_updated("lost-worker", "running", Some(3));
    let display_store = BG_DISPLAY.state();
    let display = display_store.read();
    assert_eq!(display.len(), 1);
    assert!(display[0].is_active);
    assert_eq!(display[0].id, "lost-worker");
    drop(display);
    assert_eq!(
        BG_LIVE_DETAIL.state().read()["lost-worker"].status,
        BgLiveStatus::Running
    );

    // 同样的恢复必须成立在“lost 快照删除底栏行 → running 快照”路径上。
    crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[crate::kit::acp_types::BgTaskEntry {
            task_id: "lost-worker".into(),
            kind: "agent".into(),
            summary: "current worker".into(),
            started_at: String::new(),
            pid: None,
            revision: Some(4),
            status: Some("lost".into()),
            child_thread_id: None,
        }],
        Some(4),
        BgTaskSnapshotSource::Live,
    );
    assert!(BG_DISPLAY.state().read().is_empty());
    crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[crate::kit::acp_types::BgTaskEntry {
            task_id: "lost-worker".into(),
            kind: "agent".into(),
            summary: "current worker".into(),
            started_at: String::new(),
            pid: None,
            revision: Some(5),
            status: Some("running".into()),
            child_thread_id: None,
        }],
        Some(5),
        BgTaskSnapshotSource::Live,
    );
    assert!(BG_DISPLAY.state().read()[0].is_active);
    assert_eq!(
        BG_LIVE_DETAIL.state().read()["lost-worker"].status,
        BgLiveStatus::Running
    );
}

#[test]
#[serial]
fn live_running_snapshot_recovers_activity_without_started_event() {
    let _restore = RestoreSnapshotAtoms::empty();
    let task = crate::kit::acp_types::BgTaskEntry {
        task_id: "late-snapshot".into(),
        kind: "shell".into(),
        summary: "sleep 1".into(),
        started_at: String::new(),
        pid: Some(7),
        revision: Some(1),
        status: Some("running".into()),
        child_thread_id: None,
    };
    assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
        std::slice::from_ref(&task),
        Some(1),
        BgTaskSnapshotSource::Live,
    ));
    let display_store = BG_DISPLAY.state();
    let display = display_store.read();
    assert_eq!(display.len(), 1, "漏 Started 时当前快照应补齐活动行");
    assert!(display[0].is_active);
    assert_eq!(display[0].id, task.task_id);
    drop(display);
    assert_eq!(
        BG_LIVE_DETAIL.state().read()[&task.task_id].status,
        BgLiveStatus::Running
    );
}

#[test]
#[serial]
fn historical_nonterminal_snapshots_do_not_create_live_activity() {
    let _restore = RestoreSnapshotAtoms::empty();
    let indexed_statuses = [
        Some("running"),
        Some("lost"),
        Some("reconciling"),
        Some("delivery_pending"),
        Some("unknown"),
        None,
    ]
    .into_iter()
    .enumerate();
    for (revision, status) in indexed_statuses {
        let task = crate::kit::acp_types::BgTaskEntry {
            task_id: "historical-agent".into(),
            kind: "agent".into(),
            summary: "saved task".into(),
            started_at: "2026-10-01T00:00:00Z".into(),
            pid: Some(123),
            revision: None,
            status: status.map(str::to_string),
            child_thread_id: None,
        };
        assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
            std::slice::from_ref(&task),
            Some(revision as u64),
            BgTaskSnapshotSource::Historical,
        ));
        assert!(BG_DISPLAY.state().read().is_empty());
        assert_eq!(
            BG_LIVE_DETAIL.state().read()[&task.task_id].status,
            BgLiveStatus::Unobserved
        );
        assert_eq!(
            crate::kit::atoms::BG_TASKS.state().read()[0].status,
            task.status
        );
    }
}

#[test]
#[serial]
fn historical_snapshot_cannot_resurrect_lost_task_but_live_snapshot_can() {
    let _restore = RestoreSnapshotAtoms::empty();
    let mut state = super::make_fold_test_state();
    let mut task = crate::kit::acp_types::BgTaskEntry {
        task_id: "observed-shell".into(),
        kind: "shell".into(),
        summary: "sleep 1".into(),
        started_at: String::new(),
        pid: None,
        revision: Some(1),
        status: Some("running".into()),
        child_thread_id: None,
    };
    assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[task.clone()],
        Some(1),
        BgTaskSnapshotSource::Historical,
    ));
    assert!(BG_DISPLAY.state().read().is_empty());
    task.revision = Some(2);
    super::dispatch_and_notify(&mut state, &AcpEventData::BgTaskStarted(task.clone()));
    let started_at = BG_DISPLAY.state().read()[0].created_at;
    BG_LIVE_DETAIL
        .state()
        .write()
        .get_mut(&task.task_id)
        .expect("historical snapshot cannot resurrect lost task but live snapshot can: fixture must contain the requested entry")
        .tool_cards
        .push(crate::kit::acp_types::ToolCardAccumulator::with_input(
            "unconfirmed-read".into(),
            "Read".into(),
            "file".into(),
            serde_json::json!({"file_path": "file"}),
            None,
        ));
    assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[task.clone()],
        Some(3),
        BgTaskSnapshotSource::Live,
    ));
    assert!(BG_DISPLAY.state().read()[0].is_active);
    assert_eq!(BG_DISPLAY.state().read()[0].created_at, started_at);
    assert_eq!(
        BG_LIVE_DETAIL.state().read()[&task.task_id].status,
        BgLiveStatus::Running
    );
    task.status = Some("lost".into());
    assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[task.clone()],
        Some(4),
        BgTaskSnapshotSource::Live,
    ));
    assert!(BG_DISPLAY.state().read().is_empty());
    assert_eq!(
        BG_LIVE_DETAIL.state().read()[&task.task_id].status,
        BgLiveStatus::Unobserved
    );
    let live = BG_LIVE_DETAIL.state().read().clone();
    let TuiRenderUnit::TuiToolCard(card) = &live[&task.task_id].nested_units[0] else {
        panic!("expected an unconfirmed tool record");
    };
    assert!(!card.is_running);
    assert!(card.is_error);
    assert_eq!(
        card.output_summary,
        crate::i18n::tr("shell-detail-status-unobserved")
    );
    // 历史回放只读：即使状态文字是 running，也不能复活当前活动行。
    task.status = Some("running".into());
    task.revision = Some(5);
    assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[task.clone()],
        Some(5),
        BgTaskSnapshotSource::Historical,
    ));
    assert!(BG_DISPLAY.state().read().is_empty());
    assert_eq!(
        BG_LIVE_DETAIL.state().read()[&task.task_id].status,
        BgLiveStatus::Unobserved
    );
    // 当前权威 live 快照可以恢复同一任务的活动行。
    task.revision = Some(6);
    assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[task],
        Some(6),
        BgTaskSnapshotSource::Live,
    ));
    assert!(BG_DISPLAY.state().read()[0].is_active);
    assert_eq!(
        BG_LIVE_DETAIL.state().read()["observed-shell"].status,
        BgLiveStatus::Running
    );
}

#[test]
#[serial]
fn terminal_snapshot_does_not_resurrect_a_running_task() {
    crate::kit::atoms::init_atoms();
    BG_TASK_REVISION.set(None);
    BG_DISPLAY.state().write().clear();
    BG_LIVE_DETAIL.state().write().clear();
    assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[crate::kit::acp_types::BgTaskEntry {
            task_id: "finished-shell".into(),
            kind: "shell".into(),
            summary: "sleep 1".into(),
            started_at: "2026-10-03T00:00:00Z".into(),
            pid: None,
            revision: None,
            status: Some("completed".into()),
            child_thread_id: None,
        }],
        Some(42),
        BgTaskSnapshotSource::Live,
    ));
    let entries = BG_DISPLAY.state();
    let entries = entries.read();
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].is_active);
    assert!(entries[0].completed_at.is_some());
    drop(entries);
    assert_eq!(
        BG_LIVE_DETAIL.state().read()["finished-shell"].status,
        BgLiveStatus::Succeeded
    );
    crate::kit::bg_task_live::mark_task_completed(
        "finished-shell",
        true,
        123,
        Some("saved output".into()),
    );
    assert!(crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[crate::kit::acp_types::BgTaskEntry {
            task_id: "finished-shell".into(),
            kind: "shell".into(),
            summary: "sleep 1".into(),
            started_at: "2026-10-03T00:00:00Z".into(),
            pid: None,
            revision: None,
            status: Some("completed".into()),
            child_thread_id: None,
        }],
        Some(43),
        BgTaskSnapshotSource::Live,
    ));
    let live = BG_LIVE_DETAIL.state();
    let details = live.read();
    let detail = &details["finished-shell"];
    assert_eq!(detail.status, BgLiveStatus::Succeeded);
    assert_eq!(detail.duration_ms, Some(123));
    assert_eq!(detail.output_preview.as_deref(), Some("saved output"));
    BG_TASK_REVISION.set(None);
}

#[test]
#[serial]
fn snapshot_watermark_rejects_late_started_event() {
    crate::kit::atoms::init_atoms();
    crate::kit::atoms::BG_TASK_REVISION.set(None);
    crate::kit::atoms::BG_TASKS.state().write().clear();
    BG_DISPLAY.state().write().clear();
    let mut state = make_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::BgTaskSnapshot {
            revision: Some(3),
            tasks: vec![],
            source: BgTaskSnapshotSource::Live,
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::BgTaskStarted(crate::kit::acp_types::BgTaskEntry {
            task_id: "already-finished".into(),
            kind: "shell".into(),
            summary: "echo done".into(),
            started_at: String::new(),
            pid: None,
            revision: Some(2),
            status: None,
            child_thread_id: None,
        }),
    );
    assert!(crate::kit::atoms::BG_TASKS.state().read().is_empty());
    assert!(BG_DISPLAY.state().read().is_empty());
    assert_eq!(*crate::kit::atoms::BG_TASK_REVISION.state().read(), Some(3));
    crate::kit::atoms::BG_TASK_REVISION.set(None);
}
