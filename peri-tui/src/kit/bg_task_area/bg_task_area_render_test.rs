//! 底部区域的真实渲染回归：计划可见性、执行与计划并存、三态区分、零高度与恢复。
//!
//! 组件挂载渲染走 `ratatui_kit::test_util::render_frames`，断言的是用户可见的
//! 逐行文本，而不是内部行计划。

use chrono::Duration as ChronoDuration;
use chrono::Utc;
use ratatui_kit::prelude::element;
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
    reported_rows: u16,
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
            reported_rows: BG_TASK_AREA_ROWS.get(),
        };
        BG_DISPLAY.state().write().clear();
        BG_TASKS.state().write().clear();
        BG_LIVE_DETAIL.state().write().clear();
        CRON_JOBS.state().write().clear();
        CRON_PROJECTION.set(CronProjection::default());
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
        BG_TASK_AREA_ROWS.set(self.reported_rows);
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
fn loading_failure_and_empty_snapshot_render_distinctly() {
    let _guard = BottomAtomsGuard::install();
    // 空快照：只有成功的空列表才写成「无计划」。
    CRON_PROJECTION.set(ready_projection());
    let empty = render_area(80, 24, 2);
    assert!(
        empty.contains("无计划") || empty.contains("no plans"),
        "{empty}"
    );

    // 加载中：不是零项。
    CRON_PROJECTION.set(CronProjection {
        phase: CronProjectionPhase::Loading,
        error: None,
        session_id: SESSION.into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });
    let loading = render_area(80, 24, 2);
    assert!(
        (loading.contains("读取") || loading.contains("reading")),
        "加载中必须单独呈现：{loading}"
    );
    assert!(
        !loading.contains("无计划") && !loading.contains("no plans"),
        "加载中不得显示零项：{loading}"
    );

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
    assert_ne!(empty, loading);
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
    assert!(
        !text.contains("无计划") && !text.contains("no plans"),
        "{text}"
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

#[test]
#[serial]
fn plans_do_not_touch_execution_state() {
    let _guard = BottomAtomsGuard::install();
    *CRON_JOBS.state().write() = vec![job(
        "job-tomorrow",
        true,
        Some(Utc::now() + ChronoDuration::days(1)),
    )];
    CRON_PROJECTION.set(ready_projection());
    let _ = render_area(80, 24, 2);
    assert!(
        BG_DISPLAY.state().read().is_empty(),
        "渲染计划行不得写入执行来源"
    );
    assert!(
        !crate::kit::acp_events::has_active_async_agent(),
        "等待中的计划不改变忙闲判断"
    );
}

use crate::kit::atoms::ACTIVE_SESSION_ID;
use crate::kit::atoms::BG_DISPLAY;
use crate::kit::atoms::BG_LIVE_DETAIL;
use crate::kit::atoms::BG_TASK_AREA_ROWS;
use crate::kit::atoms::BG_TASKS;
use crate::kit::atoms::BRIDGE_RESET_COUNTER;
use crate::kit::atoms::CRON_JOBS;
use crate::kit::atoms::CRON_PROJECTION;

#[test]
#[serial]
fn bottom_area_reports_its_actual_rows_for_the_input_budget() {
    let _guard = BottomAtomsGuard::install();
    *CRON_JOBS.state().write() = vec![job(
        "job-tomorrow",
        true,
        Some(Utc::now() + ChronoDuration::days(1)),
    )];
    CRON_PROJECTION.set(ready_projection());
    let _ = render_area(80, 24, 2);
    assert_eq!(
        BG_TASK_AREA_ROWS.get(),
        1,
        "一条计划只占一行，输入区只需让出一行"
    );

    // 没有可查询会话时不展示计划，实际行数回到 0。
    ACTIVE_SESSION_ID.set(String::new());
    let _ = render_area(80, 24, 2);
    assert_eq!(BG_TASK_AREA_ROWS.get(), 0);
}
