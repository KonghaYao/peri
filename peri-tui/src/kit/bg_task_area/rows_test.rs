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
        total,
        enabled,
        paused,
        next,
        stale,
    } = &rows[0]
    else {
        panic!("空间不足时必须合并为摘要: {rows:?}");
    };
    assert_eq!(*total, 4);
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
fn successful_empty_snapshot_is_zero_plans() {
    let rows = plan_bottom_rows(0, &ready(), &[], SESSION, RESET, 4);
    assert_eq!(
        rows,
        vec![BottomRow::CronSummary {
            total: 0,
            enabled: 0,
            paused: 0,
            next: None,
            stale: false
        }]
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
