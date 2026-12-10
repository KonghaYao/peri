use super::BgTaskClickRoute;
use super::DONE_KEEP_SECS;

use ratatui_kit::ratatui::layout::Rect;
use serial_test::serial;
use std::time::Instant;

fn reset_route_atoms() {
    crate::kit::atoms::init_atoms();
    BG_AGENT_IDS.state().write().clear();
}

fn sample_entry(id: &str, kind: &str) -> BgDisplayEntry {
    BgDisplayEntry {
        id: id.into(),
        linked_agent_id: None,
        agent_type: kind.into(),
        desc: "d".into(),
        current_tool: None,
        tool_count: 0,
        is_active: true,
        is_error: false,
        created_at: Instant::now(),
        completed_at: None,
    }
}

#[test]
#[serial]
fn test_route_bg_task_click_agent_shell_workflow() {
    reset_route_atoms();
    let agent = sample_entry("t-agent", "agent");
    assert_eq!(
        super::route_bg_task_click(&agent),
        BgTaskClickRoute::SubAgent {
            subagent_id: "t-agent".into()
        }
    );

    let shell = sample_entry("t-shell", "shell");
    assert_eq!(
        super::route_bg_task_click(&shell),
        BgTaskClickRoute::Shell {
            task_id: "t-shell".into()
        }
    );

    let wf = sample_entry("run-1", "workflow");
    assert_eq!(
        super::route_bg_task_click(&wf),
        BgTaskClickRoute::Workflow {
            run_id: "run-1".into()
        }
    );
}

#[test]
#[serial]
fn test_route_bg_task_click_unknown_kind_ignored() {
    reset_route_atoms();
    let bad = sample_entry("x", "cron");
    assert_eq!(
        super::route_bg_task_click(&bad),
        BgTaskClickRoute::UnknownKind
    );
}

#[test]
fn test_bg_task_hit_row_maps_sorted_index() {
    let e0 = sample_entry("a", "agent");
    let e1 = sample_entry("b", "shell");
    let sorted = super::sort_bg_display_rows(vec![&e0, &e1]);
    let area = Rect::new(0, 10, 80, 2);
    let rows = crate::kit::bg_task_area::rows::plan_bottom_rows(
        2,
        &crate::kit::atoms::CronProjection::default(),
        &[],
        "",
        0,
        2,
    );
    let hits = super::build_bg_task_line_hits(&rows, &sorted, &[]);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].row_index, 0);
    assert_eq!(hits[1].row_index, 1);

    let hit0 = super::hit_test_bg_task_line(&hits, area, 5, 10).expect("row 0");
    assert_eq!(
        hit0.target,
        BgTaskRowTarget::Execution {
            task_id: "a".into(),
            kind: "agent".into()
        }
    );
    let hit1 = super::hit_test_bg_task_line(&hits, area, 79, 11).expect("row 1");
    assert_eq!(
        hit1.target,
        BgTaskRowTarget::Execution {
            task_id: "b".into(),
            kind: "shell".into()
        }
    );
    assert!(super::hit_test_bg_task_line(&hits, area, 5, 12).is_none());
    assert!(super::hit_test_bg_task_line(&hits, area, 80, 10).is_none());
}

#[test]
#[serial]
fn plan_rows_share_geometry_with_hits_and_carry_full_ids() {
    let _guard = CronAtomsGuard::install();
    let jobs = vec![
        CronJobSummary {
            id: "job-a".into(),
            expression: "5 1 * * *".into(),
            prompt: String::new(),
            enabled: true,
            next_fire: None,
        },
        CronJobSummary {
            id: "job-b".into(),
            ..Default::default()
        },
    ];
    *CRON_JOBS.state().write() = jobs.clone();
    CRON_PROJECTION.set(projection(CronProjectionPhase::Ready, None));
    let area = Rect::new(0, 5, 80, 4);
    let rows = crate::kit::bg_task_area::rows::plan_bottom_rows(
        0,
        &CRON_PROJECTION.state().read().clone(),
        &jobs,
        "session-cron",
        BRIDGE_RESET_COUNTER.get(),
        4,
    );
    let hits = super::build_bg_task_line_hits(&rows, &[], &jobs);
    assert_eq!(hits.len(), rows.len(), "每一行计划都必须有对应热区");
    assert_eq!(
        hits[0].target,
        BgTaskRowTarget::CronPlan {
            job_id: "job-a".into()
        }
    );
    assert_eq!(
        hits[1].target,
        BgTaskRowTarget::CronPlan {
            job_id: "job-b".into()
        }
    );
    assert_eq!(hits[1].row_index, 1, "热区行序来自同一份行计划");
    assert_eq!(
        super::hit_test_bg_task_line(&hits, area, 5, 6).map(|hit| &hit.target),
        Some(&BgTaskRowTarget::CronPlan {
            job_id: "job-b".into()
        }),
        "绝对行由最近完成帧区域推导"
    );
}

#[test]
#[serial]
fn non_actionable_plan_notice_has_no_hit() {
    let _guard = CronAtomsGuard::install();
    CRON_PROJECTION.set(projection(CronProjectionPhase::Loading, None));
    let rows = crate::kit::bg_task_area::rows::plan_bottom_rows(
        0,
        &CRON_PROJECTION.state().read().clone(),
        &[],
        "session-cron",
        BRIDGE_RESET_COUNTER.get(),
        4,
    );
    let hits = super::build_bg_task_line_hits(&rows, &[], &[]);
    assert!(hits.is_empty(), "加载中的状态行不产生点击目标");
}

#[test]
#[serial]
fn hit_rows_follow_the_latest_drawn_area_when_the_bottom_grows() {
    // 底部区域贴底生长：帧 N-1 只有 1 行（y=11，底边 12），帧 N 变成 3 行（y=9）。
    // 命中必须按帧 N 绘制出来的区域推导，而不是帧 N-1 的区域。
    let jobs: Vec<CronJobSummary> = (0..3)
        .map(|index| CronJobSummary {
            id: format!("job-{index}"),
            expression: format!("expr-{index}"),
            ..Default::default()
        })
        .collect();
    let rows = crate::kit::bg_task_area::rows::plan_bottom_rows(
        0,
        &crate::kit::atoms::CronProjection {
            phase: crate::kit::atoms::CronProjectionPhase::Ready,
            error: None,
            session_id: "session-cron".into(),
            bridge_reset: BRIDGE_RESET_COUNTER.get(),
        },
        &jobs,
        "session-cron",
        BRIDGE_RESET_COUNTER.get(),
        10,
    );
    assert_eq!(rows.len(), 3);
    let hits = super::build_bg_task_line_hits(&rows, &[], &jobs);

    let grown = Rect::new(0, 9, 80, 3);
    assert_eq!(
        super::hit_test_bg_task_line(&hits, grown, 5, 9)
            .map(|hit| (hit.row_index, hit.target.clone())),
        Some((
            0,
            BgTaskRowTarget::CronPlan {
                job_id: "job-0".into()
            }
        )),
        "变高后顶部行命中第一行，而不是上一帧的错位行"
    );
    assert_eq!(
        super::hit_test_bg_task_line(&hits, grown, 5, 11)
            .map(|hit| (hit.row_index, hit.target.clone())),
        Some((
            2,
            BgTaskRowTarget::CronPlan {
                job_id: "job-2".into()
            }
        )),
        "底边不变时新增行由最近完成帧区域定位"
    );
    assert!(
        super::hit_test_bg_task_line(&hits, grown, 5, 8).is_none(),
        "区域外（顶部边框之上）不得命中"
    );
    assert!(
        super::hit_test_bg_task_line(&hits, grown, 5, 12).is_none(),
        "区域外（底边之下）不得命中"
    );
}

#[test]
#[serial]
fn viewing_a_plan_locates_it_without_toggling() {
    let _guard = CronAtomsGuard::install();
    *CRON_JOBS.state().write() = vec![CronJobSummary {
        id: "job-a".into(),
        expression: "5 1 * * *".into(),
        enabled: true,
        ..Default::default()
    }];
    CRON_PROJECTION.set(projection(CronProjectionPhase::Ready, None));
    super::apply_bg_task_click_route(BgTaskClickRoute::CronPlan {
        job_id: "job-a".into(),
    });
    assert_eq!(
        *CRON_LOCATE_JOB_ID.state().read(),
        Some("job-a".into()),
        "查看必须按完整 ID 定位"
    );
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Cron));
    assert_eq!(
        CRON_ACTION_ERROR.state().read().clone(),
        None,
        "查看不得复用会触发 toggle 的行动作"
    );
}

#[test]
#[serial]
fn viewing_a_vanished_plan_notifies_and_opens_nothing() {
    let _guard = CronAtomsGuard::install();
    CRON_PROJECTION.set(projection(CronProjectionPhase::Ready, None));
    super::apply_bg_task_click_route(BgTaskClickRoute::CronPlan {
        job_id: "job-gone".into(),
    });
    assert_eq!(*CRON_LOCATE_JOB_ID.state().read(), None);
    assert_eq!(*ACTIVE_PANEL.state().read(), None, "目标消失时不得打开面板");
    let notification = NOTIFICATION
        .state()
        .read()
        .as_ref()
        .map(|notification| notification.message.clone())
        .expect("目标消失必须提示");
    assert!(notification.contains("job-gone"), "{notification}");
}

#[test]
#[serial]
fn viewing_a_plan_from_another_session_instance_is_ignored() {
    let _guard = CronAtomsGuard::install();
    *CRON_JOBS.state().write() = vec![CronJobSummary {
        id: "job-a".into(),
        ..Default::default()
    }];
    CRON_PROJECTION.set(crate::kit::atoms::CronProjection {
        phase: CronProjectionPhase::Ready,
        error: None,
        session_id: "other-session".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });
    super::apply_bg_task_click_route(BgTaskClickRoute::CronPlan {
        job_id: "job-a".into(),
    });
    assert_eq!(*CRON_LOCATE_JOB_ID.state().read(), None);
    assert_eq!(*ACTIVE_PANEL.state().read(), None);
}

#[test]
#[serial]
fn retry_only_dispatches_from_failed_or_stale_plans() {
    let _guard = CronAtomsGuard::install();
    CRON_PROJECTION.set(projection(
        CronProjectionPhase::Failed,
        Some("cron/list: boom"),
    ));
    {
        let _retry = crate::kit::service_snapshot::RefreshGuard::install();
        super::apply_bg_task_click_route(BgTaskClickRoute::CronRetry);
        assert_eq!(
            crate::kit::service_snapshot::RefreshGuard::requests(),
            1,
            "失败状态必须允许重新查询"
        );
    }
    CRON_PROJECTION.set(projection(CronProjectionPhase::Ready, None));
    {
        let _retry = crate::kit::service_snapshot::RefreshGuard::install();
        super::apply_bg_task_click_route(BgTaskClickRoute::CronRetry);
        assert_eq!(
            crate::kit::service_snapshot::RefreshGuard::requests(),
            0,
            "成功快照上的点击不得额外请求服务"
        );
    }
}

#[test]
fn test_bg_task_area_empty_height_zero() {
    let now = Instant::now();
    let visible = super::visible_bg_display_entries(&[], now);
    assert_eq!(visible.len(), 0);
    assert_eq!(
        visible.len() as u16,
        0,
        "empty BG_DISPLAY → render height 0"
    );
}

#[test]
fn test_completed_row_drops_from_visible_bar_after_keep_secs() {
    let now = Instant::now();
    let mut entry = sample_entry("old", "shell");
    entry.is_active = false;
    entry.completed_at = Some(now - std::time::Duration::from_secs(DONE_KEEP_SECS + 1));
    let visible = super::visible_bg_display_entries(std::slice::from_ref(&entry), now);
    assert!(
        visible.is_empty(),
        "3s 后底栏行隐藏，但不删 BG_DISPLAY / 不关抽屉"
    );
}

use crate::kit::atoms::BG_AGENT_IDS;

use crate::kit::atoms::BgDisplayEntry;

/// Cron 相关 atoms 的保存/恢复——断言失败也不污染其它用例。
struct CronAtomsGuard {
    jobs: Vec<CronJobSummary>,
    projection: CronProjection,
    locate: Option<String>,
    panel: Option<PanelKind>,
    open_panels: Vec<PanelKind>,
    notification: Option<Notification>,
    action_error: Option<String>,
    session: String,
    reset: u64,
}

impl CronAtomsGuard {
    fn install() -> Self {
        let previous = Self {
            jobs: CRON_JOBS.state().read().clone(),
            projection: CRON_PROJECTION.state().read().clone(),
            locate: CRON_LOCATE_JOB_ID.state().read().clone(),
            panel: *ACTIVE_PANEL.state().read(),
            open_panels: OPEN_PANELS.state().read().clone(),
            notification: NOTIFICATION.state().write().take(),
            action_error: CRON_ACTION_ERROR.state().read().clone(),
            session: ACTIVE_SESSION_ID.state().read().clone(),
            reset: BRIDGE_RESET_COUNTER.get(),
        };
        CRON_JOBS.state().write().clear();
        CRON_PROJECTION.set(CronProjection::default());
        *CRON_LOCATE_JOB_ID.state().write() = None;
        *ACTIVE_PANEL.state().write() = None;
        OPEN_PANELS.state().write().clear();
        *NOTIFICATION.state().write() = None;
        CRON_ACTION_ERROR.set(None);
        ACTIVE_SESSION_ID.set("session-cron".into());
        previous
    }
}

impl Drop for CronAtomsGuard {
    fn drop(&mut self) {
        *CRON_JOBS.state().write() = std::mem::take(&mut self.jobs);
        CRON_PROJECTION.set(self.projection.clone());
        *CRON_LOCATE_JOB_ID.state().write() = self.locate.take();
        *ACTIVE_PANEL.state().write() = self.panel.take();
        *OPEN_PANELS.state().write() = std::mem::take(&mut self.open_panels);
        *NOTIFICATION.state().write() = self.notification.take();
        CRON_ACTION_ERROR.set(self.action_error.take());
        ACTIVE_SESSION_ID.set(std::mem::take(&mut self.session));
        BRIDGE_RESET_COUNTER.set(self.reset);
    }
}

fn projection(phase: CronProjectionPhase, error: Option<&str>) -> CronProjection {
    CronProjection {
        phase,
        error: error.map(str::to_string),
        session_id: "session-cron".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    }
}

use crate::app::panel_types::PanelKind;

use crate::kit::atoms::ACTIVE_PANEL;

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::CRON_ACTION_ERROR;

use crate::kit::atoms::CRON_JOBS;

use crate::kit::atoms::CRON_LOCATE_JOB_ID;

use crate::kit::atoms::CRON_PROJECTION;

use crate::kit::atoms::CronJobSummary;

use crate::kit::atoms::CronProjection;

use crate::kit::atoms::CronProjectionPhase;

use crate::kit::atoms::NOTIFICATION;

use crate::kit::atoms::OPEN_PANELS;

use crate::kit::atoms::Notification;

use super::BgTaskRowTarget;
