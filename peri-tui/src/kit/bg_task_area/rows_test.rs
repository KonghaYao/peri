//! 底部区域行计划的纯函数回归：计划可见性、来源连续性、空间合并与阶段区分。

use chrono::TimeZone;
use chrono::Utc;

use super::BottomRow;
use super::CronNotice;
use super::plan_bottom_rows;
use crate::kit::atoms::CronJobSummary;
use crate::kit::atoms::CronProjection;
use crate::kit::atoms::CronProjectionPhase;

const SESSION: &str = "session-a";
const RESET: u64 = 7;

fn projection(phase: CronProjectionPhase) -> CronProjection {
    CronProjection {
        phase,
        error: None,
        session_id: SESSION.into(),
        bridge_reset: RESET,
    }
}

fn ready() -> CronProjection {
    projection(CronProjectionPhase::Ready)
}

fn job(index: usize, enabled: bool, next: Option<&str>) -> CronJobSummary {
    CronJobSummary {
        id: format!("job-{index}"),
        expression: format!("expr-{index}"),
        prompt: String::new(),
        enabled,
        next_fire: next.map(|stamp| {
            chrono::DateTime::parse_from_rfc3339(stamp)
                .expect("rows fixture timestamp is valid RFC3339")
                .with_timezone(&Utc)
        }),
    }
}

fn tomorrow() -> String {
    // 与当前时刻无关的固定日期，仅用于断言时间行原样出现在计划摘要里。
    Utc.with_ymd_and_hms(2026, 12, 10, 1, 45, 0)
        .single()
        .expect("fixture instant is unambiguous")
        .to_rfc3339()
}

#[test]
fn single_enabled_plan_is_visible_without_any_execution() {
    let jobs = vec![job(0, true, Some(&tomorrow()))];
    let rows = plan_bottom_rows(0, &ready(), &jobs, SESSION, RESET, 10);
    assert_eq!(
        rows,
        vec![BottomRow::CronPlan {
            job_index: 0,
            stale: false
        }],
        "只有一条明天到期的启用计划时也必须在底部占一行"
    );
}

#[test]
fn no_budget_keeps_execution_rows_only() {
    let jobs = vec![job(0, true, Some(&tomorrow()))];
    assert_eq!(
        plan_bottom_rows(0, &ready(), &jobs, SESSION, RESET, 0),
        Vec::new(),
        "没有可用行时不占用高度"
    );
    let rows = plan_bottom_rows(2, &ready(), &jobs, SESSION, RESET, 1);
    assert_eq!(
        rows,
        vec![BottomRow::Execution { sorted_index: 0 }],
        "空间不足时执行行优先，计划行让位"
    );
}

#[test]
fn plans_from_another_session_instance_are_withdrawn() {
    let jobs = vec![job(0, true, Some(&tomorrow()))];
    let rows = plan_bottom_rows(0, &ready(), &jobs, "session-b", RESET, 10);
    assert!(rows.is_empty(), "来源不连续时不得展示旧计划");
    let rows = plan_bottom_rows(0, &ready(), &jobs, SESSION, RESET + 1, 10);
    assert!(rows.is_empty(), "前端重置代次变化后不得展示旧计划");
    let rows = plan_bottom_rows(0, &ready(), &jobs, "", RESET, 10);
    assert!(rows.is_empty(), "没有会话时不得展示计划");
}

#[test]
fn narrow_space_merges_plans_into_one_summary() {
    let jobs = vec![
        job(0, true, Some("2026-12-10T01:45:00Z")),
        job(1, true, Some("2026-12-11T01:45:00Z")),
        job(2, false, Some("2026-12-09T01:45:00Z")),
        job(3, true, None),
    ];
    let rows = plan_bottom_rows(0, &ready(), &jobs, SESSION, RESET, 2);
    assert_eq!(rows.len(), 1);
    let BottomRow::CronSummary {
        enabled,
        paused,
        next,
        stale,
    } = &rows[0]
    else {
        panic!("空间不足时必须合并为摘要: {rows:?}");
    };
    assert_eq!(*enabled, 3);
    assert_eq!(*paused, 1);
    assert!(!stale);
    assert_eq!(
        next.map(|next| next.to_rfc3339()),
        Some("2026-12-10T01:45:00+00:00".to_string()),
        "最近时间不得取暂停项或无匹配项"
    );
}

#[test]
fn states_are_distinct_and_only_failures_offer_retry() {
    let jobs = vec![job(0, true, Some(&tomorrow()))];
    let failed = CronProjection {
        error: Some("cron/list: boom".into()),
        ..projection(CronProjectionPhase::Failed)
    };
    assert_eq!(
        plan_bottom_rows(0, &failed, &jobs, SESSION, RESET, 4),
        vec![BottomRow::CronNotice {
            notice: CronNotice::Failed {
                detail: "cron/list: boom".into()
            }
        }]
    );
    assert_eq!(
        plan_bottom_rows(
            0,
            &projection(CronProjectionPhase::Loading),
            &jobs,
            SESSION,
            RESET,
            4
        ),
        vec![BottomRow::CronNotice {
            notice: CronNotice::Loading
        }]
    );
    assert_eq!(
        plan_bottom_rows(
            0,
            &projection(CronProjectionPhase::Unavailable),
            &jobs,
            SESSION,
            RESET,
            4
        ),
        vec![BottomRow::CronNotice {
            notice: CronNotice::Unavailable
        }]
    );
    assert!(
        CronNotice::Failed {
            detail: String::new()
        }
        .allows_retry()
    );
    assert!(
        CronNotice::Stale {
            detail: String::new()
        }
        .allows_retry()
    );
    assert!(!CronNotice::Loading.allows_retry());
    assert!(!CronNotice::Unavailable.allows_retry());
}

#[test]
fn stale_failure_keeps_marked_read_only_plans() {
    let jobs = vec![job(0, true, Some(&tomorrow()))];
    let stale = CronProjection {
        error: Some("cron/list: timeout".into()),
        ..projection(CronProjectionPhase::Stale)
    };
    let rows = plan_bottom_rows(0, &stale, &jobs, SESSION, RESET, 4);
    assert_eq!(
        rows,
        vec![
            BottomRow::CronNotice {
                notice: CronNotice::Stale {
                    detail: "cron/list: timeout".into()
                }
            },
            BottomRow::CronPlan {
                job_index: 0,
                stale: true
            }
        ],
        "暂时失败保留上次成功值，但每行都标记过期"
    );
    // 只有一行预算时保留状态行，计划行让位。
    let rows = plan_bottom_rows(0, &stale, &jobs, SESSION, RESET, 1);
    assert_eq!(
        rows,
        vec![BottomRow::CronNotice {
            notice: CronNotice::Stale {
                detail: "cron/list: timeout".into()
            }
        }]
    );
}

#[test]
fn successful_empty_snapshot_occupies_no_row() {
    let rows = plan_bottom_rows(0, &ready(), &[], SESSION, RESET, 4);
    assert!(
        rows.is_empty(),
        "成功的空快照表示零项，底部区域不为此占行：{rows:?}"
    );
    let rows = plan_bottom_rows(0, &ready(), &[], SESSION, RESET, 1);
    assert!(rows.is_empty(), "只有一行预算时零项同样不占行：{rows:?}");
}

#[test]
fn stale_with_no_jobs_keeps_only_the_stale_notice() {
    let stale = CronProjection {
        error: Some("cron/list: timeout".into()),
        ..projection(CronProjectionPhase::Stale)
    };
    let rows = plan_bottom_rows(0, &stale, &[], SESSION, RESET, 4);
    assert_eq!(
        rows,
        vec![BottomRow::CronNotice {
            notice: CronNotice::Stale {
                detail: "cron/list: timeout".into()
            }
        }],
        "过期但没有计划可读时只保留状态行，不额外追加零计划摘要"
    );
}

#[test]
fn twelve_row_terminal_keeps_three_transcript_rows() {
    let term_h = 12;
    let status = crate::kit::layout::layout_plan(term_h).status_bar.height();
    let budget = super::bottom_area_budget(term_h, status);
    assert_eq!(budget, 2, "12 行终端最多给底部区域 2 行");
    let jobs = vec![job(0, true, None), job(1, true, None)];
    let rows = plan_bottom_rows(0, &ready(), &jobs, SESSION, RESET, budget);
    assert_eq!(rows.len(), 2, "底部行占满预算");
    assert_eq!(
        crate::kit::layout::input_height_budget(term_h, status, rows.len() as u16),
        3,
        "底部行占满预算时 transcript 仍有 3 行"
    );
}

/// AppShell 用 `planned_bottom_rows` 推导输入区预算：零项不得扣掉输入/transcript 行。
#[test]
fn empty_snapshot_does_not_consume_the_bottom_budget() {
    let term_h = 12;
    let status = crate::kit::layout::layout_plan(term_h).status_bar.height();
    let budget = super::bottom_area_budget(term_h, status);
    let bottom_rows = crate::kit::bg_task_area::planned_bottom_rows(
        &[],
        &ready(),
        &[],
        SESSION,
        RESET,
        peri_time::monotonic_now(),
        budget,
    );
    assert_eq!(bottom_rows, 0, "零计划且无执行时底部区域不占用行");
    assert_eq!(
        crate::kit::layout::input_height_budget(term_h, status, bottom_rows),
        crate::kit::layout::input_height_budget(term_h, status, 0),
        "零项快照不得改变输入区预算"
    );
    // 对照：同样的预算下，一条计划真实占行并扣减输入预算。
    let jobs = vec![job(0, true, None)];
    let with_plan = plan_bottom_rows(0, &ready(), &jobs, SESSION, RESET, budget);
    assert_eq!(with_plan.len(), 1, "非空计划仍逐条占行");
}
