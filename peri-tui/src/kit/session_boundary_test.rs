use serial_test::serial;

use super::PanelKind;
use super::atoms;

#[test]
#[serial]
fn session_boundary_discards_previous_thread_switch_confirmation() {
    atoms::CONFIRM_PAYLOAD.set(Some(atoms::ConfirmPayload::new(
        "switch".into(),
        "running tasks".into(),
        vec![],
        atoms::ConfirmAction::ThreadSwitch {
            target_id: "old-target".into(),
            source_identity: Some(("old".into(), 1)),
        },
    )));
    atoms::POPUP_KIND.set(Some(atoms::PopupKind::Confirm));
    super::project_session_boundary(Some("another-session"));
    assert!(atoms::CONFIRM_PAYLOAD.state().read().is_none());
    assert!(atoms::POPUP_KIND.state().read().is_none());
}

#[test]
#[serial]
fn test_session_boundary_clears_both_interaction_surfaces() {
    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_hitl = atoms::HITL_PENDING.state().read().clone();
    let old_ask = atoms::ASK_USER_PENDING.state().read().clone();
    let old_focus = atoms::FOCUSED_ENTRY.state().read().clone();
    *atoms::FOCUSED_ENTRY.state().write() = Some(atoms::FocusedEntry { slot: 7, key: None });
    super::project_session_boundary(Some("target"));
    assert_eq!(atoms::ACTIVE_SESSION_ID.state().read().as_str(), "target");
    assert!(atoms::HITL_PENDING.state().read().is_none());
    assert!(atoms::ASK_USER_PENDING.state().read().is_none());
    assert!(
        atoms::FOCUSED_ENTRY.state().read().is_none(),
        "session boundary clears focus in the window/gap region"
    );
    *atoms::ACTIVE_SESSION_ID.state().write() = old_active;
    *atoms::HITL_PENDING.state().write() = old_hitl;
    *atoms::ASK_USER_PENDING.state().write() = old_ask;
    *atoms::FOCUSED_ENTRY.state().write() = old_focus;
}

#[test]
#[serial]
fn test_session_boundary_clears_goal_projection_and_panel() {
    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = atoms::BRIDGE_RESET_COUNTER.get();
    let old_goal = atoms::GOAL_SNAPSHOT.state().read().clone();
    let old_active_panel = *atoms::ACTIVE_PANEL.state().read();
    let old_open_panels = atoms::OPEN_PANELS.state().read().clone();
    *atoms::GOAL_SNAPSHOT.state().write() = Some(atoms::GoalSnapshot {
        objective: Some("old goal".into()),
        status: Some(peri_acp_types::goal::GoalStatus::Active),
        continuation_count: 4,
        ..Default::default()
    });
    *atoms::OPEN_PANELS.state().write() = vec![PanelKind::Goal];
    *atoms::ACTIVE_PANEL.state().write() = Some(PanelKind::Goal);

    super::project_session_boundary(Some("next"));

    assert!(atoms::GOAL_SNAPSHOT.state().read().is_none());
    assert!(!atoms::OPEN_PANELS.state().read().contains(&PanelKind::Goal));
    assert_ne!(*atoms::ACTIVE_PANEL.state().read(), Some(PanelKind::Goal));

    *atoms::ACTIVE_SESSION_ID.state().write() = old_active;
    atoms::BRIDGE_RESET_COUNTER.set(old_reset);
    *atoms::GOAL_SNAPSHOT.state().write() = old_goal;
    *atoms::ACTIVE_PANEL.state().write() = old_active_panel;
    *atoms::OPEN_PANELS.state().write() = old_open_panels;
}

#[test]
#[serial]
fn session_switch_removes_previous_session_background_tasks() {
    use crate::kit::acp_types::BgTaskEntry;
    use crate::kit::atoms::{BgDisplayEntry, BgLiveDetail};
    use std::time::Instant;

    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = atoms::BRIDGE_RESET_COUNTER.get();
    let old_tasks = atoms::BG_TASKS.state().read().clone();
    let old_display = atoms::BG_DISPLAY.state().read().clone();
    let old_live = atoms::BG_LIVE_DETAIL.state().read().clone();
    let old_selected = atoms::SELECTED_BG_TASK_ID.state().read().clone();

    atoms::BG_TASKS.state().write().push(BgTaskEntry {
        task_id: "previous-shell".into(),
        kind: "shell".into(),
        summary: "sleep 10".into(),
        started_at: String::new(),
        pid: None,
        revision: None,
        status: None,
        child_thread_id: None,
    });
    atoms::BG_DISPLAY.state().write().push(BgDisplayEntry {
        id: "previous-shell".into(),
        linked_agent_id: None,
        agent_type: "shell".into(),
        desc: "sleep 10".into(),
        current_tool: None,
        tool_count: 0,
        is_active: true,
        is_error: false,
        created_at: Instant::now(),
        completed_at: None,
    });
    atoms::BG_LIVE_DETAIL
        .state()
        .write()
        .insert("previous-shell".into(), BgLiveDetail::default());
    *atoms::SELECTED_BG_TASK_ID.state().write() = Some("previous-shell".into());

    super::project_session_boundary(Some("next-session"));

    assert!(atoms::BG_TASKS.state().read().is_empty());
    assert!(atoms::BG_DISPLAY.state().read().is_empty());
    assert!(atoms::BG_LIVE_DETAIL.state().read().is_empty());
    assert!(atoms::SELECTED_BG_TASK_ID.state().read().is_none());

    *atoms::ACTIVE_SESSION_ID.state().write() = old_active;
    atoms::BRIDGE_RESET_COUNTER.set(old_reset);
    *atoms::BG_TASKS.state().write() = old_tasks;
    *atoms::BG_DISPLAY.state().write() = old_display;
    *atoms::BG_LIVE_DETAIL.state().write() = old_live;
    *atoms::SELECTED_BG_TASK_ID.state().write() = old_selected;
}

#[test]
#[serial]
fn same_session_replay_keeps_running_background_task() {
    use crate::kit::acp_types::BgTaskEntry;

    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = atoms::BRIDGE_RESET_COUNTER.get();
    let old_tasks = atoms::BG_TASKS.state().read().clone();
    *atoms::ACTIVE_SESSION_ID.state().write() = "current".into();
    atoms::BG_TASKS.state().write().push(BgTaskEntry {
        task_id: "still-running".into(),
        kind: "shell".into(),
        summary: "long command".into(),
        started_at: String::new(),
        pid: None,
        revision: None,
        status: None,
        child_thread_id: None,
    });

    super::project_session_boundary(Some("current"));

    assert!(
        atoms::BG_TASKS
            .state()
            .read()
            .iter()
            .any(|task| task.task_id == "still-running")
    );

    *atoms::ACTIVE_SESSION_ID.state().write() = old_active;
    atoms::BRIDGE_RESET_COUNTER.set(old_reset);
    *atoms::BG_TASKS.state().write() = old_tasks;
}

#[test]
#[serial]
fn session_boundary_resets_stale_program_status() {
    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_status = *atoms::PROGRAM_STATUS.state().read();
    atoms::PROGRAM_STATUS.set(crate::kit::program_status::ProgramStatus::Done);

    super::project_session_boundary(Some("next-status"));

    assert_eq!(
        *atoms::PROGRAM_STATUS.state().read(),
        crate::kit::program_status::ProgramStatus::Idle,
        "切会话后不得继续上报上一会话的 done"
    );

    *atoms::ACTIVE_SESSION_ID.state().write() = old_active;
    atoms::PROGRAM_STATUS.set(old_status);
}

#[test]
#[serial]
fn session_boundary_clears_the_mermaid_detail_and_full_state() {
    use peri_tui_components::mermaid::engine::RenderEngine;
    use peri_tui_components::mermaid::stream::DiagramMode;

    use crate::kit::markdown::{MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef};
    use crate::kit::mermaid::{FullState, MERMAID_DETAIL, MERMAID_FULL, MermaidDetail};

    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    *atoms::ACTIVE_SESSION_ID.state().write() = "old-session".to_string();
    let key = MermaidFenceKey {
        message: MermaidMessageIdentity {
            session_id: "old-session".to_string(),
            message: MermaidMessageRef::Persistent("m1".to_string()),
        },
        open_start: 0,
    };
    *MERMAID_DETAIL.state().write() = Some(MermaidDetail {
        key,
        source: "flowchart LR\nA-->B\n".to_string(),
        width: 80,
        mode: DiagramMode::Flowchart,
        overview: None,
        overview_error: None,
        slot: None,
        vm_hash: None,
    });
    *MERMAID_FULL.state().write() = FullState::Pending {
        width: 80,
        engine: RenderEngine::Limu,
    };

    super::project_session_boundary(Some("next-session"));

    assert!(
        MERMAID_DETAIL.state().read().is_none(),
        "切会话必须清空图详情身份"
    );
    assert!(
        matches!(*MERMAID_FULL.state().read(), FullState::Idle),
        "切会话必须让在跑/排队的全图任务失效"
    );

    *atoms::ACTIVE_SESSION_ID.state().write() = old_active;
}

#[test]
#[serial]
fn session_boundary_withdraws_cron_plans_and_locate_requests() {
    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = atoms::BRIDGE_RESET_COUNTER.get();
    let old_jobs = atoms::CRON_JOBS.state().read().clone();
    let old_projection = atoms::CRON_PROJECTION.state().read().clone();
    let old_locate = atoms::CRON_LOCATE_JOB_ID.state().read().clone();
    *atoms::CRON_JOBS.state().write() = vec![atoms::CronJobSummary {
        id: "job-a".into(),
        expression: "5 1 * * *".into(),
        ..Default::default()
    }];
    atoms::CRON_PROJECTION.set(atoms::CronProjection {
        phase: atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: "old-session".into(),
        bridge_reset: old_reset,
    });
    *atoms::CRON_LOCATE_JOB_ID.state().write() = Some("job-a".into());
    let old_snapshot = atoms::SERVICE_SNAPSHOT.state().read().clone();
    {
        let handle = atoms::SERVICE_SNAPSHOT.state();
        let mut snapshot = handle.write();
        snapshot.cron_total = 3;
        snapshot.cron_enabled = 2;
    }

    super::project_session_boundary(Some("new-session"));

    assert!(
        atoms::CRON_JOBS.state().read().is_empty(),
        "会话边界必须同步撤下旧计划列表"
    );
    let snapshot_handle = atoms::SERVICE_SNAPSHOT.state();
    let snapshot = snapshot_handle.read();
    assert_eq!(snapshot.cron_total, 0, "边界必须同步撤下旧计划计数");
    assert_eq!(snapshot.cron_enabled, 0);
    drop(snapshot);
    let projection = atoms::CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        atoms::CronProjectionPhase::Loading,
        "新会话在取得首个成功快照前只能是读取中"
    );
    assert!(projection.error.is_none());
    assert_eq!(
        projection.session_id, "new-session",
        "边界后的读取阶段必须带上新会话作用域"
    );
    assert_eq!(projection.bridge_reset, atoms::BRIDGE_RESET_COUNTER.get());
    assert_eq!(*atoms::CRON_LOCATE_JOB_ID.state().read(), None);

    super::project_session_boundary(None);
    assert_eq!(
        atoms::CRON_PROJECTION.state().read().phase,
        atoms::CronProjectionPhase::Unavailable,
        "关闭会话后计划不可用，而不是零项"
    );

    *atoms::CRON_JOBS.state().write() = old_jobs;
    atoms::CRON_PROJECTION.set(old_projection);
    *atoms::CRON_LOCATE_JOB_ID.state().write() = old_locate;
    *atoms::ACTIVE_SESSION_ID.state().write() = old_active;
    atoms::BRIDGE_RESET_COUNTER.set(old_reset);
    atoms::SERVICE_SNAPSHOT.set(old_snapshot);
}

/// 同号会话重载也是新实例：列表、计数与读取阶段都必须撤下，不能沿用旧的 Ready。
#[test]
#[serial]
fn same_session_reload_withdraws_cron_lists_and_counts() {
    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = atoms::BRIDGE_RESET_COUNTER.get();
    let old_jobs = atoms::CRON_JOBS.state().read().clone();
    let old_projection = atoms::CRON_PROJECTION.state().read().clone();
    let old_snapshot = atoms::SERVICE_SNAPSHOT.state().read().clone();

    atoms::ACTIVE_SESSION_ID.set("session-a".into());
    *atoms::CRON_JOBS.state().write() = vec![atoms::CronJobSummary {
        id: "job-a".into(),
        ..Default::default()
    }];
    atoms::CRON_PROJECTION.set(atoms::CronProjection {
        phase: atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: old_reset,
    });
    {
        let handle = atoms::SERVICE_SNAPSHOT.state();
        let mut snapshot = handle.write();
        snapshot.cron_total = 1;
        snapshot.cron_enabled = 1;
    }

    // 同一 thread 号重新载入：会话号不变，实例已经不同。
    super::project_session_boundary(Some("session-a"));

    assert!(
        atoms::CRON_JOBS.state().read().is_empty(),
        "同号重载后不得沿用上一实例的计划列表"
    );
    let projection = atoms::CRON_PROJECTION.state().read().clone();
    assert_eq!(projection.phase, atoms::CronProjectionPhase::Loading);
    assert_ne!(
        projection.bridge_reset, old_reset,
        "重载必须推进前端重置代次"
    );
    assert_eq!(projection.session_id, "session-a");
    let snapshot_handle = atoms::SERVICE_SNAPSHOT.state();
    let snapshot = snapshot_handle.read();
    assert_eq!(snapshot.cron_total, 0);
    assert_eq!(snapshot.cron_enabled, 0);
    drop(snapshot);

    *atoms::CRON_JOBS.state().write() = old_jobs;
    atoms::CRON_PROJECTION.set(old_projection);
    *atoms::ACTIVE_SESSION_ID.state().write() = old_active;
    atoms::BRIDGE_RESET_COUNTER.set(old_reset);
    atoms::SERVICE_SNAPSHOT.set(old_snapshot);
}

#[test]
#[serial]
fn session_boundary_clears_old_history_before_publishing_new_identity() {
    use crate::kit::atoms::{SESSION_QUEST_MODE, ViewModelsSnapshot};
    use crate::kit::tui_render_unit::{TuiRenderUnit, TuiUserBubble};
    use crate::kit::{quest, session_boundary::set_boundary_probe};
    use std::sync::{Arc, Mutex};

    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let old_mode = SESSION_QUEST_MODE.state().read().clone();
    let old_view = atoms::VIEW_MODELS.state().read().clone();
    let old_beta = atoms::QUEST_MODE.get();

    quest::apply_quest_mode_beta(false);
    atoms::ACTIVE_SESSION_ID.set("race-old".into());
    *atoms::VIEW_MODELS.state().write() = ViewModelsSnapshot {
        items: im::Vector::from(vec![TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(
            "[Qold] old quest".into(),
        ))]),
        generation: 1,
    };

    let observations = Arc::new(Mutex::new(Vec::new()));
    let probe_observations = Arc::clone(&observations);
    set_boundary_probe(Some(Box::new(move || {
        // 模拟渲染线程在边界窗口内读取/同步：旧历史必须已清空，新身份尚未发布。
        let view_empty = atoms::VIEW_MODELS.state().read().items.is_empty();
        let active = atoms::ACTIVE_SESSION_ID.state().read().clone();
        let mode = quest::session_active();
        quest::sync_session_mode();
        probe_observations
            .lock()
            .expect("observations mutex")
            .push((view_empty, active, mode));
    })));
    super::project_session_boundary(Some("race-new"));
    set_boundary_probe(None);

    let observed = observations.lock().expect("observations mutex");
    let (view_empty, active, mode) = observed.first().expect("probe must run");
    assert!(*view_empty, "旧历史必须在新身份发布前清空");
    assert_eq!(active, "race-old", "实测点仍处于旧身份窗口");
    assert!(!*mode, "旧历史不能再被推断到新会话");
    drop(observed);
    assert_eq!(SESSION_QUEST_MODE.state().read().session, "race-new");
    assert_eq!(
        SESSION_QUEST_MODE.state().read().mode,
        None,
        "无标记新会话只可临时显示 beta，不能被边界写 pin"
    );
    let mark = crate::kit::quest::session::mark_path(&dirs::home_dir().expect("HOME"), "race-new");
    assert!(!mark.exists(), "边界窗口不得为新会话落盘标记");

    atoms::ACTIVE_SESSION_ID.set(old_active);
    atoms::BRIDGE_RESET_COUNTER.set(old_epoch);
    SESSION_QUEST_MODE.set(old_mode);
    *atoms::VIEW_MODELS.state().write() = old_view;
    quest::apply_quest_mode_beta(old_beta);
}
