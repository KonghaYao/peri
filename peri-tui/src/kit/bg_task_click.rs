//! BgTask 底栏行点击：命中几何、行目标路由与 D4 遮挡谓词（纯函数 + handler 接线）。
//!
//! 底部区域的执行行与 Cron 计划行共用同一份最近完成帧几何。执行行点击时按稳定
//! 身份回查当前显示行；计划行的「查看」只定位完整 ID，不复用会触发启停/取消的
//! 行动作，目标消失或来源不连续时停止并提示。

use crate::app::panel_types::PanelKind;
use crate::i18n;

use crate::kit::atoms::BgDisplayEntry;

use crate::kit::bg_task_area::rows::BottomRow;

use ratatui_kit::ratatui::layout::Rect;
use std::time::{Duration, Instant};

/// 与 `bg_task_area` 渲染层一致的完成后保留时长（秒）。
pub const DONE_KEEP_SECS: u64 = 3;

const UNKNOWN_KIND_NOTIFY_SECS: u64 = 2;
const TARGET_GONE_NOTIFY_SECS: u64 = 2;

/// 单行热区目标（稳定身份；行号由最近完成帧的区域在命中时推导）。
///
/// [Why 不存绝对行号] `AreaTracker` 在 update 期读到的是上一帧区域，而底部区域的
/// 高度（因此 y）随计划行数变化：把区域与行号在构建期焊死会让高度变化帧的命中
/// 整体错位。这里只存行计划里的相对行序，命中时用**最近完成帧**的区域推导绝对行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgTaskLineHit {
    pub target: BgTaskRowTarget,
    pub row_index: usize,
}

/// 一行所指向的目标。执行行保留 `kind` 供点击时按当前显示行重新路由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BgTaskRowTarget {
    Execution {
        task_id: String,
        kind: String,
    },
    /// 只查看：定位完整计划 ID，不改变启停。
    CronPlan {
        job_id: String,
    },
    /// 合并的计划摘要：只打开面板。
    CronSummary,
    /// 失败/过期状态行：按当前作用域重读一次。
    CronRetry,
}

/// 按 kind 路由结果（纯函数输出；由 handler 写入 atom 并 `open_panel`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BgTaskClickRoute {
    SubAgent { subagent_id: String },
    Shell { task_id: String },
    Workflow { run_id: String },
    CronPlan { job_id: String },
    CronSummary,
    CronRetry,
    UnknownKind,
}

fn safe_elapsed(later: Instant, earlier: Instant) -> Duration {
    if later >= earlier {
        later.duration_since(earlier)
    } else {
        Duration::ZERO
    }
}

/// 与渲染相同的 active 过滤（活跃 + 3s 缓冲）。
pub fn visible_bg_display_entries(
    entries: &[BgDisplayEntry],
    now: Instant,
) -> Vec<&BgDisplayEntry> {
    entries
        .iter()
        .filter(|e| {
            e.is_active
                || e.completed_at
                    .is_none_or(|t| safe_elapsed(now, t).as_secs() < DONE_KEEP_SECS)
        })
        .collect()
}

/// 与渲染相同的排序：活跃在前。
pub fn sort_bg_display_rows(mut active: Vec<&BgDisplayEntry>) -> Vec<&BgDisplayEntry> {
    active.sort_by_key(|e| (!e.is_active, e.completed_at));
    active
}

/// 由行计划与同一帧的输入构建每行热区（行序 = 绘制行序）。
///
/// 只有可操作的行进入命中表：加载中/不可用的状态行不产生点击目标。绝对行号不在
/// 这里固定——命中时按最近完成帧的区域推导，高度变化不会错行。
pub(crate) fn build_bg_task_line_hits(
    rows: &[BottomRow],
    sorted: &[&BgDisplayEntry],
    jobs: &[crate::kit::atoms::CronJobSummary],
) -> Vec<BgTaskLineHit> {
    rows.iter()
        .enumerate()
        .filter_map(|(row_index, row)| {
            let target = match row {
                BottomRow::Execution { sorted_index } => {
                    let entry = sorted.get(*sorted_index)?;
                    BgTaskRowTarget::Execution {
                        task_id: entry.id.clone(),
                        kind: entry.agent_type.clone(),
                    }
                }
                BottomRow::CronPlan { job_index, .. } => BgTaskRowTarget::CronPlan {
                    job_id: jobs.get(*job_index)?.id.clone(),
                },
                BottomRow::CronSummary { .. } => BgTaskRowTarget::CronSummary,
                BottomRow::CronNotice { notice } => {
                    if !notice.allows_retry() {
                        return None;
                    }
                    BgTaskRowTarget::CronRetry
                }
            };
            Some(BgTaskLineHit { target, row_index })
        })
        .collect()
}

/// 命中测试：列须在 area 宽度内，行须匹配某一热区行（整行可点）。
///
/// `area` 必须是**最近完成帧**的区域（事件期读取绘制回填值）；热区行号 = 该区域
/// 顶边 + 行计划序，和当前帧绘制出来的行逐一对应。
pub fn hit_test_bg_task_line(
    hits: &[BgTaskLineHit],
    area: Rect,
    column: u16,
    row: u16,
) -> Option<&BgTaskLineHit> {
    let right = area.x.saturating_add(area.width);
    if column < area.x || column >= right {
        return None;
    }
    hits.iter().find(|h| {
        h.row_index < area.height as usize && area.y.saturating_add(h.row_index as u16) == row
    })
}

/// 按 `agent_type` 路由；agent 行用 identity 解析 subagent id。
pub fn route_bg_task_click(entry: &BgDisplayEntry) -> BgTaskClickRoute {
    match entry.agent_type.as_str() {
        "agent" => {
            let subagent_id = crate::kit::bg_task_identity::resolve_subagent_id_for_display(entry)
                .unwrap_or_else(|| entry.id.clone());
            BgTaskClickRoute::SubAgent { subagent_id }
        }
        "shell" => BgTaskClickRoute::Shell {
            task_id: entry.id.clone(),
        },
        "workflow" => BgTaskClickRoute::Workflow {
            run_id: entry.id.clone(),
        },
        _ => BgTaskClickRoute::UnknownKind,
    }
}

/// 点击一行时复核目标，再转成动作路由。
///
/// 执行行按稳定 `task_id` 回查当前显示行（行序变化不影响）；回查不到说明目标已
/// 消失，本次点击不落到别的任务上。Cron 目标在 [`apply_bg_task_click_route`] 里
/// 再核对来源连续性。
pub fn route_row_target(target: &BgTaskRowTarget) -> Option<BgTaskClickRoute> {
    match target {
        BgTaskRowTarget::Execution { task_id, .. } => {
            let entries = crate::kit::atoms::BG_DISPLAY.state().read().clone();
            let now = peri_time::monotonic_now();
            let visible = visible_bg_display_entries(&entries, now);
            let entry = visible.iter().find(|entry| entry.id == *task_id)?;
            Some(route_bg_task_click(entry))
        }
        BgTaskRowTarget::CronPlan { job_id } => Some(BgTaskClickRoute::CronPlan {
            job_id: job_id.clone(),
        }),
        BgTaskRowTarget::CronSummary => Some(BgTaskClickRoute::CronSummary),
        BgTaskRowTarget::CronRetry => Some(BgTaskClickRoute::CronRetry),
    }
}

/// 将路由结果落到选中 atom 并打开面板（未知 kind 仅通知，不打开）。
pub fn apply_bg_task_click_route(route: BgTaskClickRoute) {
    match route {
        BgTaskClickRoute::SubAgent { subagent_id } => {
            crate::kit::panels::subagent_detail::open_root(subagent_id);
        }
        BgTaskClickRoute::Shell { task_id } => {
            *SELECTED_BG_TASK_ID.state().write() = Some(task_id);
            crate::kit::panel_registry::open_panel(PanelKind::ShellDetail);
        }
        BgTaskClickRoute::Workflow { run_id } => {
            *SELECTED_WORKFLOW_RUN_ID.state().write() = Some(run_id);
            crate::kit::panel_registry::open_panel(PanelKind::Workflow);
        }
        BgTaskClickRoute::CronPlan { job_id } => locate_cron_plan(job_id),
        BgTaskClickRoute::CronSummary => open_cron_panel_if_current(),
        BgTaskClickRoute::CronRetry => retry_cron_projection(),
        BgTaskClickRoute::UnknownKind => {
            *NOTIFICATION.state().write() = Some(Notification {
                message: i18n::tr("bg-task-unknown-kind"),
                until: peri_time::monotonic_now() + Duration::from_secs(UNKNOWN_KIND_NOTIFY_SECS),
            });
        }
    }
}

/// 当前 Cron 快照是否仍属于这个会话实例。来源不连续时不展示、也不操作旧值。
fn current_cron_projection() -> Option<crate::kit::atoms::CronProjection> {
    let projection = crate::kit::atoms::CRON_PROJECTION.state().read().clone();
    let session = crate::kit::atoms::ACTIVE_SESSION_ID.state().read().clone();
    let reset = crate::kit::atoms::BRIDGE_RESET_COUNTER.get();
    projection
        .matches_scope(&session, reset)
        .then_some(projection)
}

/// 查看计划：按完整 ID 定位，不触发启停。
fn locate_cron_plan(job_id: String) {
    let Some(projection) = current_cron_projection() else {
        return;
    };
    if !projection.has_readable_jobs()
        || !crate::kit::atoms::CRON_JOBS
            .state()
            .read()
            .iter()
            .any(|job| job.id == job_id)
    {
        // 点击与动作之间列表已更新：删除/重建不可逆，不能落到同位置的新项上。
        *NOTIFICATION.state().write() = Some(Notification {
            message: i18n::tr_args(
                "bg-task-cron-target-gone",
                &[("target".into(), fluent_bundle::FluentValue::from(job_id))],
            ),
            until: peri_time::monotonic_now() + Duration::from_secs(TARGET_GONE_NOTIFY_SECS),
        });
        return;
    }
    *crate::kit::atoms::CRON_LOCATE_JOB_ID.state().write() = Some(job_id);
    crate::kit::panel_registry::open_panel(PanelKind::Cron);
}

fn open_cron_panel_if_current() {
    if current_cron_projection().is_some_and(|projection| projection.has_readable_jobs()) {
        crate::kit::panel_registry::open_panel(PanelKind::Cron);
    }
}

fn retry_cron_projection() {
    let Some(projection) = current_cron_projection() else {
        return;
    };
    // 只有失败/过期状态才提供重读：成功快照与「能力不可用」都不额外请求服务。
    if !matches!(
        projection.phase,
        crate::kit::atoms::CronProjectionPhase::Failed
            | crate::kit::atoms::CronProjectionPhase::Stale
    ) {
        return;
    }
    crate::kit::service_snapshot::spawn_cron_refresh();
}

/// 在 sorted 索引处取条目并路由（handler 用）。
pub fn route_bg_task_click_at_index(
    sorted: &[&BgDisplayEntry],
    sorted_index: usize,
) -> Option<BgTaskClickRoute> {
    sorted
        .get(sorted_index)
        .map(|entry| route_bg_task_click(entry))
}

#[cfg(test)]
#[path = "bg_task_click_test.rs"]
mod tests;

use crate::kit::atoms::NOTIFICATION;

use crate::kit::atoms::Notification;

use crate::kit::atoms::SELECTED_BG_TASK_ID;

use crate::kit::atoms::SELECTED_WORKFLOW_RUN_ID;
