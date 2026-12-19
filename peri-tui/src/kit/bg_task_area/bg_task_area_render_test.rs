//! 底部区域的真实渲染回归：计划可见性、执行与计划并存、三态区分、零高度与恢复。
//!
//! 组件挂载渲染走 `ratatui_kit::test_util::render_frames`，断言的是用户可见的
//! 逐行文本，而不是内部行计划。

use chrono::Duration as ChronoDuration;
use chrono::Utc;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::layout::Direction;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::widgets::Paragraph;
use serial_test::serial;

use crate::kit::atoms::BgDisplayEntry;
use crate::kit::atoms::CronJobSummary;
use crate::kit::atoms::CronProjection;
use crate::kit::atoms::CronProjectionPhase;

const SESSION: &str = "session-cron-bottom";

fn job(id: &str, enabled: bool, next: Option<chrono::DateTime<Utc>>) -> CronJobSummary {
    CronJobSummary {
        id: id.into(),
        expression: "5 1 * * *".into(),
        prompt: "daily report".into(),
        enabled,
        next_fire: next,
    }
}

fn display_entry(id: &str, kind: &str) -> BgDisplayEntry {
    BgDisplayEntry {
        id: id.into(),
        linked_agent_id: None,
        agent_type: kind.into(),
        desc: "long running work".into(),
        current_tool: None,
        tool_count: 0,
        is_active: true,
        is_error: false,
        created_at: peri_time::monotonic_now(),
        completed_at: None,
    }
}

fn ready_projection() -> CronProjection {
    CronProjection {
        phase: CronProjectionPhase::Ready,
        error: None,
        session_id: SESSION.into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    }
}

/// 全局 atoms 的保存/恢复——断言失败也不污染其它测试。
struct BottomAtomsGuard {
    display: Vec<BgDisplayEntry>,
    jobs: Vec<CronJobSummary>,
    projection: CronProjection,
    session: String,
    reset: u64,
    tasks: Vec<crate::kit::atoms::BgTaskEntry>,
    live: std::collections::HashMap<String, crate::kit::atoms::BgLiveDetail>,
    program_status: crate::kit::program_status::ProgramStatus,
    selected_bg_task: Option<String>,
    selected_workflow: Option<String>,
    locate: Option<String>,
}

impl BottomAtomsGuard {
    fn install() -> Self {
        let previous = Self {
            display: BG_DISPLAY.state().read().clone(),
            jobs: CRON_JOBS.state().read().clone(),
            projection: CRON_PROJECTION.state().read().clone(),
            session: ACTIVE_SESSION_ID.state().read().clone(),
            reset: BRIDGE_RESET_COUNTER.get(),
            tasks: BG_TASKS.state().read().clone(),
            live: BG_LIVE_DETAIL.state().read().clone(),
            program_status: *crate::kit::atoms::PROGRAM_STATUS.state().read(),
            selected_bg_task: crate::kit::atoms::SELECTED_BG_TASK_ID
                .state()
                .read()
                .clone(),
            selected_workflow: crate::kit::atoms::SELECTED_WORKFLOW_RUN_ID
                .state()
                .read()
                .clone(),
            locate: crate::kit::atoms::CRON_LOCATE_JOB_ID.state().read().clone(),
        };
        BG_DISPLAY.state().write().clear();
        BG_TASKS.state().write().clear();
        BG_LIVE_DETAIL.state().write().clear();
        CRON_JOBS.state().write().clear();
        CRON_PROJECTION.set(CronProjection::default());
        *crate::kit::atoms::CRON_LOCATE_JOB_ID.state().write() = None;
        ACTIVE_SESSION_ID.set(SESSION.into());
        previous
    }
}

impl Drop for BottomAtomsGuard {
    fn drop(&mut self) {
        *BG_DISPLAY.state().write() = std::mem::take(&mut self.display);
        *CRON_JOBS.state().write() = std::mem::take(&mut self.jobs);
        CRON_PROJECTION.set(self.projection.clone());
        ACTIVE_SESSION_ID.set(std::mem::take(&mut self.session));
        BRIDGE_RESET_COUNTER.set(self.reset);
        *BG_TASKS.state().write() = std::mem::take(&mut self.tasks);
        *BG_LIVE_DETAIL.state().write() = std::mem::take(&mut self.live);
        *crate::kit::atoms::PROGRAM_STATUS.state().write() = self.program_status;
        *crate::kit::atoms::SELECTED_BG_TASK_ID.state().write() = self.selected_bg_task.take();
        *crate::kit::atoms::SELECTED_WORKFLOW_RUN_ID.state().write() =
            self.selected_workflow.take();
        *crate::kit::atoms::CRON_LOCATE_JOB_ID.state().write() = self.locate.take();
    }
}

fn buffer_text(buf: &ratatui_kit::ratatui::buffer::Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn render_area(width: u16, height: u16, frames: usize) -> String {
    buffer_text(&ratatui_kit::test_util::render_frames(
        element!(super::BgTaskArea(max_width: width as usize, max_height: 10u16)),
        width,
        height,
        frames,
    ))
}

/// 指定高度预算时的一帧——用于验证「没有可用行则回收高度」。
fn render_area_with_budget(width: u16, height: u16, budget: u16) -> String {
    buffer_text(&ratatui_kit::test_util::render_frames(
        element!(super::BgTaskArea(max_width: width as usize, max_height: budget)),
        width,
        height,
        2,
    ))
}

#[test]
#[serial]
fn single_plan_expiring_tomorrow_is_visible_at_the_bottom() {
    let _guard = BottomAtomsGuard::install();
    let next = Utc::now() + ChronoDuration::days(1);
    *CRON_JOBS.state().write() = vec![job("job-tomorrow", true, Some(next))];
    CRON_PROJECTION.set(ready_projection());

    let text = render_area(80, 24, 2);
    assert!(
        text.contains("5 1 * * *"),
        "只有一条明天到期的启用计划时也必须在最底部可见：{text}"
    );
    assert!(
        text.contains("已启用") || text.contains("enabled"),
        "计划行必须陈述启停状态：{text}"
    );
    let next = crate::kit::cron_format::format_plan_time(next);
    assert!(
        text.contains(&next),
        "计划时间必须带日期与时区（期望 {next}）：{text}"
    );
}

#[test]
#[serial]
fn executions_and_plans_are_shown_separately() {
    let _guard = BottomAtomsGuard::install();
    let next = Utc::now() + ChronoDuration::days(1);
    *BG_DISPLAY.state().write() = vec![display_entry("task-shell", "shell")];
    *CRON_JOBS.state().write() = vec![job("job-tomorrow", true, Some(next))];
    CRON_PROJECTION.set(ready_projection());

    let text = render_area(80, 24, 2);
    assert!(text.contains("shell"), "执行行必须展示：{text}");
    assert!(
        text.contains("5 1 * * *"),
        "计划行必须在同一帧里单独展示：{text}"
    );
    let shell_line = text
        .lines()
        .position(|line| line.contains("shell"))
        .expect("执行行必须存在");
    let plan_line = text
        .lines()
        .position(|line| line.contains("5 1 * * *"))
        .expect("计划行必须存在");
    assert!(
        shell_line < plan_line,
        "执行行在前、计划行在后，两者不混算：{text}"
    );
}

#[test]
#[serial]
fn loading_is_quiet_while_failure_and_empty_render_distinctly() {
    let _guard = BottomAtomsGuard::install();
    // 成功的空快照表示零项：底部不出现任何 Cron 行。
    CRON_PROJECTION.set(ready_projection());
    let empty = render_area(80, 24, 2);
    assert!(
        empty.trim().is_empty(),
        "空快照不得渲染计划行或状态行：{empty:?}"
    );

    // 加载中：不占行；避免启动时闪出“读取计划中”，加载完成后再决定展示内容。
    CRON_PROJECTION.set(CronProjection {
        phase: CronProjectionPhase::Loading,
        error: None,
        session_id: SESSION.into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });
    let loading = render_area(80, 24, 2);
    assert!(loading.trim().is_empty(), "加载中不得占行：{loading:?}");

    // 读取失败：带原因和重试入口。
    CRON_PROJECTION.set(CronProjection {
        phase: CronProjectionPhase::Failed,
        error: Some("cron/list: boom".into()),
        session_id: SESSION.into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });
    let failed = render_area(80, 24, 2);
    assert!(
        failed.contains("cron/list: boom"),
        "读取失败必须给出本来源原因：{failed}"
    );
    assert!(
        failed.contains("重试") || failed.contains("retry"),
        "读取失败必须提供重新查询入口：{failed}"
    );
    assert_eq!(empty, loading, "加载中与空快照都不占行");
    assert_ne!(loading, failed);
}

#[test]
#[serial]
fn unavailable_is_not_reported_as_zero_plans() {
    let _guard = BottomAtomsGuard::install();
    CRON_PROJECTION.set(CronProjection {
        phase: CronProjectionPhase::Unavailable,
        error: None,
        session_id: SESSION.into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });
    let text = render_area(80, 24, 2);
    assert!(
        text.contains("不可用") || text.contains("unavailable"),
        "不可用必须单独呈现：{text}"
    );
    assert_eq!(
        text.lines().filter(|line| !line.trim().is_empty()).count(),
        1,
        "不可用只占一行状态行，不追加零项摘要：{text}"
    );
}

/// #757 回归：成功但不含任何计划的快照不得在底部占一行。
#[test]
#[serial]
fn ready_empty_snapshot_occupies_no_bottom_row() {
    let _guard = BottomAtomsGuard::install();
    CRON_PROJECTION.set(ready_projection());

    // 1 行视口：旧行为会在这一行画出「◷ Cron  无计划」。
    let one_row = render_area_with_budget(80, 1, 10);
    assert!(
        one_row.trim().is_empty(),
        "零计划时底部区域不得占用任何一行：{one_row:?}"
    );
    let full = render_area(80, 24, 2);
    assert!(full.trim().is_empty(), "零计划且无执行时底部为空：{full:?}");

    // 同场景下执行行照常占行——不是「整体不渲染」。
    *BG_DISPLAY.state().write() = vec![display_entry("task-shell", "shell")];
    let with_execution = render_area(80, 24, 2);
    assert!(
        with_execution.contains("shell"),
        "执行行不受零计划影响：{with_execution}"
    );
    assert_eq!(
        with_execution
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        1,
        "零计划只留下执行行：{with_execution}"
    );
}

#[test]
#[serial]
fn stale_plans_are_marked_and_keep_read_only_values() {
    let _guard = BottomAtomsGuard::install();
    let next = Utc::now() + ChronoDuration::days(1);
    *CRON_JOBS.state().write() = vec![job("job-stale", true, Some(next))];
    CRON_PROJECTION.set(CronProjection {
        phase: CronProjectionPhase::Stale,
        error: Some("cron/list: timeout".into()),
        session_id: SESSION.into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });
    let text = render_area(80, 24, 2);
    assert!(
        text.contains("5 1 * * *"),
        "过期值仍可作为只读列表展示：{text}"
    );
    assert!(
        text.contains("过期") || text.contains("stale"),
        "保留值必须标记过期：{text}"
    );
    assert!(
        text.contains("cron/list: timeout"),
        "失败原因必须保留：{text}"
    );
}

#[test]
#[serial]
fn plan_rows_are_truncated_to_the_band_width() {
    let _guard = BottomAtomsGuard::install();
    *CRON_JOBS.state().write() = vec![CronJobSummary {
        expression: "*/5 * * * * * * * * * * * * * * * * * * * * * * * * *".into(),
        ..job("job-wide", true, Some(Utc::now() + ChronoDuration::days(1)))
    }];
    CRON_PROJECTION.set(ready_projection());
    let text = render_area(40, 24, 2);
    let line = text
        .lines()
        .find(|line| line.contains('\u{25F7}'))
        .expect("窄屏仍必须有计划行");
    assert!(
        unicode_width::UnicodeWidthStr::width(line.trim_end()) <= 40,
        "计划行不得超出带宽: {line:?}"
    );
    assert!(
        line.contains('\u{2026}'),
        "超宽内容必须截断并标记: {line:?}"
    );
}

#[test]
#[serial]
fn zero_budget_reclaims_height_and_restores_with_space() {
    let _guard = BottomAtomsGuard::install();
    let next = Utc::now() + ChronoDuration::days(1);
    *CRON_JOBS.state().write() = vec![job("job-tomorrow", true, Some(next))];
    CRON_PROJECTION.set(ready_projection());

    let status_rows = crate::kit::layout::layout_plan(4).status_bar.height();
    assert_eq!(
        crate::kit::bg_task_area::rows::bottom_area_budget(4, status_rows),
        0,
        "矮终端不得占用消息/输入空间"
    );
    let cramped = render_area_with_budget(80, 4, 0);
    assert!(
        !cramped.contains("5 1 * * *"),
        "没有可用行时不得渲染计划：{cramped}"
    );
    // 键盘查询入口不受底部行数影响。
    assert!(
        crate::kit::panel_registry::PANELS
            .iter()
            .any(|panel| panel.slash_command == "cron-list")
    );

    let restored = render_area(80, 24, 2);
    assert!(
        restored.contains("5 1 * * *"),
        "尺寸恢复后按当前快照重绘计划行：{restored}"
    );
}

/// 计划行只读：与活动执行同屏时不改忙闲、程序状态、活跃计数与取消资格。
///
/// 空 `BG_TASKS` 下断言「没有活动执行」天然成立，不能证明任何事；这里先把一条
/// 正在运行的后台 agent 放进执行状态，再渲染并点击计划行，逐项证明执行侧未被触碰。
#[test]
#[serial]
fn plans_do_not_touch_execution_state() {
    use crate::kit::atoms::BgLiveStatus;
    use crate::kit::program_status::ProgramStatus;

    let _guard = BottomAtomsGuard::install();
    let _panels = PanelStackGuard::cleared();
    let next = Utc::now() + ChronoDuration::days(1);
    *BG_TASKS.state().write() = vec![crate::kit::acp_types::BgTaskEntry {
        task_id: "task-agent".into(),
        kind: "agent".into(),
        summary: "running worker".into(),
        started_at: String::new(),
        pid: None,
        revision: Some(1),
        status: Some("running".into()),
        child_thread_id: None,
    }];
    *BG_LIVE_DETAIL.state().write() = std::collections::HashMap::from([(
        "task-agent".to_string(),
        crate::kit::atoms::BgLiveDetail {
            status: BgLiveStatus::Running,
            kind: "agent".into(),
            summary: "running worker".into(),
            ..Default::default()
        },
    )]);
    *BG_DISPLAY.state().write() = vec![display_entry("task-agent", "agent")];
    crate::kit::program_status::publish(ProgramStatus::Working);
    let execution_selection = crate::kit::atoms::SELECTED_BG_TASK_ID
        .state()
        .read()
        .clone();
    assert!(
        crate::kit::acp_events::has_active_agent_or_workflow(),
        "夹具必须先有一条活动执行，断言才有证明力"
    );

    *CRON_JOBS.state().write() = vec![job("job-tomorrow", true, Some(next))];
    CRON_PROJECTION.set(ready_projection());
    let text = render_area(80, 24, 2);
    assert!(
        text.contains("5 1 * * *"),
        "计划行必须与执行行同帧可见：{text}"
    );
    assert!(
        text.contains("running worker") || text.contains("agent"),
        "执行行必须同时可见：{text}"
    );

    // 点击计划行只定位完整 ID（打开面板、写定位请求），不属于任何执行动作。
    crate::kit::bg_task_click::apply_bg_task_click_route(
        crate::kit::bg_task_click::BgTaskClickRoute::CronPlan {
            job_id: "job-tomorrow".into(),
        },
    );

    assert!(
        crate::kit::acp_events::has_active_agent_or_workflow(),
        "计划不得改变忙闲判断"
    );
    assert_eq!(
        *crate::kit::atoms::PROGRAM_STATUS.state().read(),
        ProgramStatus::Working,
        "计划不得改写程序状态"
    );
    let tasks = BG_TASKS.state().read().clone();
    assert_eq!(tasks.len(), 1, "计划不得增删执行来源");
    assert_eq!(tasks[0].task_id, "task-agent");
    assert!(
        !crate::kit::bg_task_status::BgTaskStatus::classify(tasks[0].status.as_deref())
            .is_terminal(),
        "执行仍是活动任务，取消资格不变"
    );
    assert_eq!(
        BG_LIVE_DETAIL.state().read()["task-agent"].status,
        BgLiveStatus::Running,
        "计划不得改写执行明细"
    );
    let display = BG_DISPLAY.state().read().clone();
    assert_eq!(display.len(), 1, "计划不得增删显示行");
    assert!(
        display[0].is_active,
        "状态栏活跃计数的唯一来源不得被计划改写"
    );
    assert_eq!(
        crate::kit::atoms::SELECTED_BG_TASK_ID
            .state()
            .read()
            .clone(),
        execution_selection,
        "计划点击不得借用执行选择 atom"
    );
    assert_eq!(
        crate::kit::atoms::CRON_LOCATE_JOB_ID
            .state()
            .read()
            .as_deref(),
        Some("job-tomorrow"),
        "计划点击只产生一次定位请求"
    );
}

use crate::kit::atoms::ACTIVE_SESSION_ID;
use crate::kit::atoms::BG_DISPLAY;
use crate::kit::atoms::BG_LIVE_DETAIL;
use crate::kit::atoms::BG_TASKS;
use crate::kit::atoms::BRIDGE_RESET_COUNTER;
use crate::kit::atoms::CRON_JOBS;
use crate::kit::atoms::CRON_PROJECTION;

/// 面板栈的保存/恢复：面板浮层会替换 transcript 区域，布局断言必须从空栈开始。
struct PanelStackGuard {
    active: Option<crate::app::panel_types::PanelKind>,
    open: Vec<crate::app::panel_types::PanelKind>,
}

impl PanelStackGuard {
    fn cleared() -> Self {
        let guard = Self {
            active: *crate::kit::atoms::ACTIVE_PANEL.state().read(),
            open: crate::kit::atoms::OPEN_PANELS.state().read().clone(),
        };
        *crate::kit::atoms::ACTIVE_PANEL.state().write() = None;
        *crate::kit::atoms::OPEN_PANELS.state().write() = Vec::new();
        guard
    }
}

impl Drop for PanelStackGuard {
    fn drop(&mut self) {
        *crate::kit::atoms::ACTIVE_PANEL.state().write() = self.active;
        *crate::kit::atoms::OPEN_PANELS.state().write() = std::mem::take(&mut self.open);
    }
}

/// transcript 的行数：SessionColumn 中输入区（队列行或 composer 顶边框）之上的行数。
fn transcript_rows(text: &str) -> usize {
    text.lines()
        .position(|line| {
            let trimmed = line.trim();
            (trimmed.chars().count() > 10 && trimmed.chars().all(|ch| ch == '\u{2500}'))
                || trimmed.starts_with("\u{00b7} queued-")
        })
        .unwrap_or_else(|| text.lines().count())
}

/// 组合渲染：底部占非零行数、输入区有多行（排队项）时，transcript 仍至少 3 行。
///
/// 布局与 AppShell 的槽位分配一致：SessionColumn（Fill）+ 状态栏占位（Length 4）
/// + BgTaskArea（Length = 本帧计划行数）。输入预算必须扣掉**本帧**底部行数；沿用
/// 上一帧值（0）时 composer 会多占两行，把 transcript 压到 1 行。
#[test]
#[serial]
fn composed_layout_keeps_three_transcript_rows_with_a_multiline_composer() {
    use crate::kit::atoms::BufferedInput;
    use crate::kit::atoms::INPUT_BUFFER;
    use crate::kit::atoms::ViewModelsSnapshot;

    let _guard = BottomAtomsGuard::install();
    let _panels = PanelStackGuard::cleared();
    let previous_vms = VIEW_MODELS.state().read().clone();
    let previous_input = INPUT_BUFFER.state().read().clone();
    ACTIVE_SESSION_ID.set(SESSION.into());
    *VIEW_MODELS.state().write() = ViewModelsSnapshot {
        generation: 1,
        items: (0..6)
            .map(|index| {
                crate::kit::tui_render_unit::TuiRenderUnit::TuiUserBubble(
                    crate::kit::tui_render_unit::TuiUserBubble {
                        text: format!("msg-{index}"),
                        attachments: Vec::new(),
                        content_hash: index,
                        reminder: None,
                        source: None,
                        message_id: None,
                    },
                )
            })
            .collect(),
    };
    INPUT_BUFFER
        .state()
        .write()
        .extend((0..3).map(|index| BufferedInput {
            text: format!("queued-{index}"),
            ..Default::default()
        }));
    // 底部两行计划：本帧计划行数 = 2（不是上一帧的 0）。
    *CRON_JOBS.state().write() = (0..2)
        .map(|index| {
            job(
                &format!("job-{index}"),
                true,
                Some(Utc::now() + ChronoDuration::days(1)),
            )
        })
        .collect();
    CRON_PROJECTION.set(ready_projection());

    let term_h = 12u16;
    let plan = crate::kit::layout::layout_plan(term_h);
    let status_rows = plan.status_bar.height();
    let budget = crate::kit::bg_task_area::rows::bottom_area_budget(term_h, status_rows);
    let jobs = CRON_JOBS.state().read().clone();
    let display = BG_DISPLAY.state().read().clone();
    let bottom_rows = crate::kit::bg_task_area::planned_bottom_rows(
        &display,
        &ready_projection(),
        &jobs,
        SESSION,
        BRIDGE_RESET_COUNTER.get(),
        peri_time::monotonic_now(),
        budget,
    );
    assert_eq!(bottom_rows, 2, "两条计划占两行");

    let render = |bottom_rows: u16, max_height: u16| {
        buffer_text(&ratatui_kit::test_util::render_frames(
            element! {
                View(
                    flex_direction: Direction::Vertical,
                    width: Constraint::Fill(1),
                    height: Constraint::Fill(1),
                ) {
                    SessionColumn(
                        plan: plan,
                        bottom_rows: bottom_rows,
                        term_h: term_h,
                        grid: crate::kit::message_area::grid::GridSpec::grid_for(80),
                    )
                    View(height: Constraint::Length(status_rows)) {
                        Text(text: Paragraph::new(Line::from("status")))
                    }
                    BgTaskArea(max_width: 78usize, max_height: max_height)
                }
            },
            80,
            term_h,
            3,
        ))
    };

    let text = render(bottom_rows, bottom_rows);
    let rows_kept = transcript_rows(&text);
    assert!(
        rows_kept >= 3,
        "transcript 至少保留 3 行，实际 {rows_kept}：\n{text}"
    );
    assert!(
        !text.contains("queued-"),
        "预算不足时队列必须让位给 transcript：\n{text}"
    );
    assert!(text.contains("5 1 * * *"), "底部计划行必须可见：\n{text}");

    // 反向证明：预算使用上一帧的 0 时，多行输入区会把 transcript 压到 3 行以下。
    let stale = render(0, budget);
    assert!(
        transcript_rows(&stale) < 3,
        "陈旧预算（0）应当暴露本帧滞后问题：\n{stale}"
    );
    assert!(
        stale.contains("queued-"),
        "陈旧预算下队列仍占行（这正是被修复的滞后）：\n{stale}"
    );

    // 父组件算完首读 0 行后，子组件读到刚到达的两条计划；本帧仍按 0 行绘制。
    let late = render(0, 0);
    assert!(
        transcript_rows(&late) >= 3,
        "迟到快照不能挤压消息：\n{late}"
    );
    assert!(!late.contains("5 1 * * *"), "迟到快照应等下一帧：\n{late}");

    *VIEW_MODELS.state().write() = previous_vms;
    *INPUT_BUFFER.state().write() = previous_input;
}

#[test]
#[serial]
fn planned_rows_match_the_rendered_height_without_a_previous_frame() {
    let _guard = BottomAtomsGuard::install();
    let next = Utc::now() + ChronoDuration::days(1);
    *CRON_JOBS.state().write() = vec![job("job-tomorrow", true, Some(next))];
    CRON_PROJECTION.set(ready_projection());
    let jobs = CRON_JOBS.state().read().clone();
    let budget = 10u16;
    assert_eq!(
        super::super::planned_bottom_rows(
            &[],
            &ready_projection(),
            &jobs,
            SESSION,
            BRIDGE_RESET_COUNTER.get(),
            peri_time::monotonic_now(),
            budget,
        ),
        1,
        "一条计划只占一行，输入区只需让出一行"
    );
    // 行数随本帧输入变化，不需要等上一帧上报：底部变高时预算立即扣掉新行。
    *CRON_JOBS.state().write() = (0..3)
        .map(|i| job(&format!("job-{i}"), true, Some(next)))
        .collect();
    let jobs = CRON_JOBS.state().read().clone();
    assert_eq!(
        super::super::planned_bottom_rows(
            &[],
            &ready_projection(),
            &jobs,
            SESSION,
            BRIDGE_RESET_COUNTER.get(),
            peri_time::monotonic_now(),
            budget,
        ),
        3,
        "计划行数变化必须在同一帧反映到输入预算"
    );
    // 没有可查询会话时不展示计划，预算回到 0。
    assert_eq!(
        super::super::planned_bottom_rows(
            &[],
            &ready_projection(),
            &jobs,
            "",
            BRIDGE_RESET_COUNTER.get(),
            peri_time::monotonic_now(),
            budget,
        ),
        0
    );
}

use crate::kit::atoms::VIEW_MODELS;
use crate::kit::bg_task_area::BgTaskArea;
use crate::kit::layout::SessionColumn;

/// 真实链路（可覆盖部分）：底部区域真实挂载 → 鼠标事件 → hit → route → 打开 Cron
/// 面板 → 按完整 ID 定位并高亮。
///
/// 限制：`render_frames` 不投递框架事件（无 PTY），因此「鼠标事件」由组件挂载取得
/// 的最近完成帧区域与热区驱动**组件事件闭包使用的同一处理函数**
/// （`handle_mouse_click`）；框架的命中过滤与事件投递只能由真实终端覆盖。
#[test]
#[serial]
fn mouse_click_chain_locates_the_plan_in_the_cron_panel() {
    use crate::app::panel_types::PanelKind;
    use crate::kit::atoms::ACTIVE_PANEL;
    use crate::kit::atoms::CRON_LOCATE_JOB_ID;
    use ratatui_kit::crossterm::event::KeyModifiers;
    use ratatui_kit::crossterm::event::MouseButton;
    use ratatui_kit::crossterm::event::MouseEvent;
    use ratatui_kit::crossterm::event::MouseEventKind;

    let _guard = BottomAtomsGuard::install();
    let _panels = PanelStackGuard::cleared();
    let previous_locate = CRON_LOCATE_JOB_ID.state().read().clone();
    *CRON_LOCATE_JOB_ID.state().write() = None;
    ACTIVE_SESSION_ID.set(SESSION.into());
    *CRON_JOBS.state().write() = vec![
        CronJobSummary {
            id: "job-0".into(),
            expression: "5 1 * * *".into(),
            prompt: "daily".into(),
            enabled: true,
            next_fire: Some(Utc::now() + ChronoDuration::days(1)),
        },
        CronJobSummary {
            id: "job-1".into(),
            expression: "15 2 * * *".into(),
            prompt: "weekly".into(),
            enabled: true,
            next_fire: Some(Utc::now() + ChronoDuration::days(2)),
        },
    ];
    CRON_PROJECTION.set(ready_projection());

    let captured = std::rc::Rc::new(std::cell::RefCell::new(None));
    super::super::install_probe(Box::new({
        let captured = captured.clone();
        move |panel: super::super::MountedBottomArea| {
            *captured.borrow_mut() = Some((panel.area.get(), panel.hits.read().clone()));
        }
    }));
    let _ = ratatui_kit::test_util::render_frames(
        element!(super::super::BgTaskArea(max_width: 78usize, max_height: 10u16)),
        80,
        10,
        3,
    );
    super::super::clear_probe();

    let (area, hits) = captured
        .borrow()
        .clone()
        .expect("底部区域挂载后必须上报最近完成帧与热区");
    let area = area.expect("第二帧起已有绘制区域");
    let hit = hits
        .iter()
        .find(|hit| {
            hit.target
                == crate::kit::bg_task_click::BgTaskRowTarget::CronPlan {
                    job_id: "job-1".into(),
                }
        })
        .expect("第二条计划必须有热区")
        .clone();
    let mouse = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: area.x.saturating_add(2),
        row: area.y.saturating_add(hit.row_index as u16),
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(
        super::super::handle_mouse_click(Some(area), &hits, &mouse),
        EventResult::Consumed,
        "点击计划行必须被消费"
    );
    assert_eq!(
        *ACTIVE_PANEL.state().read(),
        Some(PanelKind::Cron),
        "点击计划行必须打开 Cron 面板"
    );
    assert_eq!(
        *CRON_LOCATE_JOB_ID.state().read(),
        Some("job-1".into()),
        "定位请求必须携带完整计划 ID"
    );
    assert!(
        crate::kit::atoms::CRON_ACTION_ERROR
            .state()
            .read()
            .is_none(),
        "查看不得触发启停动作"
    );

    // 面板按完整 ID 定位到第二行（顺序变化的定位语义由面板测试覆盖细节）。
    let text = buffer_text(&ratatui_kit::test_util::render_frames(
        element!(crate::kit::panels::cron::CronPanel()),
        60,
        18,
        2,
    ));
    assert!(
        text.contains("> 2. 15 2 * * *"),
        "面板必须高亮被定位的完整 ID 对应行：\n{text}"
    );

    *CRON_LOCATE_JOB_ID.state().write() = previous_locate;
}

#[test]
fn execution_rows_follow_the_injected_theme_and_error_has_priority() {
    let mut entry = display_entry("task", "shell");
    let mut sem = peri_theme::builtin::light_theme().semantic;
    sem.status.running = ratatui::style::Color::Indexed(245);
    for (active, tool, failed, symbol, color) in [
        (true, None, false, "◎", sem.status.warning),
        (true, Some("Read"), false, "●", sem.status.running),
        (false, Some("Read"), false, "✔", sem.status.success),
        (true, Some("Read"), true, "✗", sem.status.error),
    ] {
        entry.is_active = active;
        entry.current_tool = tool.map(str::to_owned);
        entry.is_error = failed;
        let line = super::render_entry_line(&entry, entry.created_at, 40, &sem);
        assert_eq!(line.spans[0].content, symbol);
        assert_eq!(line.spans[0].style.fg, Some(color));
        assert_eq!(line.spans.last().unwrap().style.fg, Some(sem.text.muted));
    }
}
