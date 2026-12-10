//! 底部逐行区域的行计划：执行行 + 计划行/摘要/状态行。
//!
//! 纯函数。绘制与点击命中都消费同一份结果，几何与语义不会各算一遍。
//! 计划行只陈述计划本身（表达式、启停、下次时刻），不推断执行结果——调度健康
//! 没有独立证据时，底部区域不把「等待中的计划」写成运行中或已成功。

use chrono::DateTime;
use chrono::Utc;

use crate::kit::atoms::CronJobSummary;
use crate::kit::atoms::CronProjection;
use crate::kit::atoms::CronProjectionPhase;
use crate::kit::cron_format;

/// 底部区域之外必须保留的消息行（transcript 下限，见 `layout` 的 §11 预算）。
pub(crate) const RESERVED_MESSAGE_ROWS: u16 = 3;
/// 底部区域之外必须保留的输入行（composer 提示 + 编辑行 + 缓冲）。
pub(crate) const RESERVED_COMPOSER_ROWS: u16 = 3;

/// 底部区域可用总行数：终端高度扣掉状态栏与消息/输入的下限。
#[must_use]
pub(crate) fn bottom_area_budget(term_h: u16, status_bar_rows: u16) -> u16 {
    term_h.saturating_sub(
        status_bar_rows.saturating_add(RESERVED_MESSAGE_ROWS + RESERVED_COMPOSER_ROWS),
    )
}

/// Cron 状态行（无计划内容可读时）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CronNotice {
    /// 本实例尚未取得成功快照。
    Loading,
    /// 没有可查询的会话/客户端。
    Unavailable,
    /// 读取失败且没有可保留的只读值。
    Failed { detail: String },
    /// 读取失败，仍展示同一作用域上次成功值（只读、已标记过期）。
    Stale { detail: String },
}

impl CronNotice {
    /// 状态行是否提供「重新查询」动作。
    #[must_use]
    pub(crate) fn allows_retry(&self) -> bool {
        matches!(self, Self::Failed { .. } | Self::Stale { .. })
    }
}

/// 底部区域的一行。`sorted_index` / `job_index` 指向同一帧的计划输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BottomRow {
    /// 第 `sorted_index` 条活跃执行行。
    Execution { sorted_index: usize },
    /// 第 `job_index` 条计划。
    CronPlan { job_index: usize, stale: bool },
    /// 合并后的计划摘要（空间不足以逐条展示时）。
    CronSummary {
        total: usize,
        enabled: usize,
        paused: usize,
        next: Option<DateTime<Utc>>,
        stale: bool,
    },
    /// 计划状态行。
    CronNotice { notice: CronNotice },
}

/// 生成底部区域的行计划。
///
/// - 执行行优先，保持当前活动的可见性；
/// - 计划只在来源连续（会话号与重置代次都一致）时展示；
/// - 空间不足时合并为一条摘要，完全没有可用行时不占用高度。
#[must_use]
pub(crate) fn plan_bottom_rows(
    executions: usize,
    cron: &CronProjection,
    jobs: &[CronJobSummary],
    session_id: &str,
    bridge_reset: u64,
    budget: u16,
) -> Vec<BottomRow> {
    let budget = budget as usize;
    let mut rows = Vec::new();
    let execution_rows = executions.min(budget);
    rows.extend((0..execution_rows).map(|sorted_index| BottomRow::Execution { sorted_index }));
    let remaining = budget - execution_rows;
    if remaining == 0 {
        return rows;
    }
    // 无法证明仍是同一会话实例时，旧计划不参与展示。
    if !cron.matches_scope(session_id, bridge_reset) {
        return rows;
    }
    let stale = cron.phase == CronProjectionPhase::Stale;
    let mut remaining = remaining;
    match cron.phase {
        CronProjectionPhase::Unavailable => {
            rows.push(BottomRow::CronNotice {
                notice: CronNotice::Unavailable,
            });
            return rows;
        }
        CronProjectionPhase::Loading => {
            rows.push(BottomRow::CronNotice {
                notice: CronNotice::Loading,
            });
            return rows;
        }
        CronProjectionPhase::Failed => {
            // 失败且没有可保留的只读值：不展示任何计划行。
            rows.push(BottomRow::CronNotice {
                notice: CronNotice::Failed {
                    detail: cron.error.clone().unwrap_or_default(),
                },
            });
            return rows;
        }
        CronProjectionPhase::Stale => {
            rows.push(BottomRow::CronNotice {
                // 过期只读值必须带原因；来源缺失时给出明确说明，避免渲染成空的「读取失败：」。
                notice: CronNotice::Stale {
                    detail: cron
                        .error
                        .clone()
                        .unwrap_or_else(|| crate::i18n::tr("bg-task-cron-stale-reason")),
                },
            });
            remaining -= 1;
        }
        CronProjectionPhase::Ready => {}
    }
    if remaining == 0 {
        return rows;
    }
    rows.extend(plan_rows(jobs, remaining, stale));
    rows
}

/// 计划内容行：能放下就逐条，放不下合并一条摘要。
fn plan_rows(jobs: &[CronJobSummary], remaining: usize, stale: bool) -> Vec<BottomRow> {
    if jobs.is_empty() {
        return vec![BottomRow::CronSummary {
            total: 0,
            enabled: 0,
            paused: 0,
            next: None,
            stale,
        }];
    }
    if jobs.len() <= remaining {
        return (0..jobs.len())
            .map(|job_index| BottomRow::CronPlan { job_index, stale })
            .collect();
    }
    vec![BottomRow::CronSummary {
        total: jobs.len(),
        enabled: jobs.iter().filter(|job| job.enabled).count(),
        paused: jobs.iter().filter(|job| !job.enabled).count(),
        next: cron_format::nearest_next_fire(jobs),
        stale,
    }]
}

#[cfg(test)]
#[path = "rows_test.rs"]
mod tests;
