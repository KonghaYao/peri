//! 后台任务显示区域组件。
//!
//! 位于 AppShell 根层 StatusBar 下方，每行展示一个活跃的 bg subagent / bg shell / workflow 任务。
//! 格式：`● coder  修改文档  2m15s`，空态高度 0。

mod status_symbol;

pub(crate) mod rows;

/// 本帧底部区域将占用的行数——与组件绘制共用同一份纯函数。
///
/// AppShell 在 update 期用同一批 atom 计算输入区预算。底部区域的高度随计划/执行
/// 行数变化，任何「上一帧上报值」都会在变高帧少扣一行，把 transcript 压到 3 行
/// 以下；这里直接算本帧可确定的行数，预算不再滞后。
///
/// `now` 由 AppShell 采样后同时传给绘制组件：两个消费者用同一时刻判断「完成 3s
/// 缓冲」是否仍然可见，不会因为各自读时钟而在过渡帧差一行。
#[must_use]
pub(crate) fn planned_bottom_rows(
    display: &[crate::kit::atoms::BgDisplayEntry],
    projection: &crate::kit::atoms::CronProjection,
    jobs: &[crate::kit::atoms::CronJobSummary],
    session_id: &str,
    bridge_reset: u64,
    now: std::time::Instant,
    budget: u16,
) -> u16 {
    let active = crate::kit::bg_task_click::visible_bg_display_entries(display, now);
    let sorted = crate::kit::bg_task_click::sort_bg_display_rows(active);
    rows::plan_bottom_rows(
        sorted.len(),
        projection,
        jobs,
        session_id,
        bridge_reset,
        budget,
    )
    .len() as u16
}

#[expect(
    clippy::module_inception,
    reason = "The style guide keeps the facade declarative and names the implementation leaf after its primary type."
)]
mod bg_task_area;
pub use bg_task_area::*;
