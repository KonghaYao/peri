//! One synchronous projection boundary for interactive session transitions.

use crate::app::panel_types::PanelKind;
use crate::kit::program_status::{self, ProgramStatus};
use crate::kit::{acp_events, atoms, input_history, panel_registry};

/// Project a session transition before the client route can accept reverse work.
///
/// This is deliberately synchronous: the lifecycle operation gate is held by
/// the caller across this complete projection.
pub fn project_session_boundary(target_session_id: Option<&str>) {
    project_session_boundary_inner(target_session_id, true, false);
}

/// 新建会话的边界：空历史本身就是权威结果，首个被接受请求即可固定模式。
pub(crate) fn project_session_boundary_new(target_session_id: Option<&str>) {
    project_session_boundary_inner(target_session_id, true, true);
}

/// 候选 `session/resume` 的边界：本地状态照常清空，但不关闭当前 V2 窗口。
///
/// initial 只是窗口替换的候选；旧窗口的服务端票据必须活到候选发布成功。失败后
/// 恢复快照时若票据已被关闭，page/body 只会得到 `window_closed`。暂存登记跨越
/// 边界保留，恢复时才能把候选期的旧流更新按 seq 并回同一窗口。
pub(crate) fn project_session_boundary_retaining_history(target_session_id: Option<&str>) {
    project_session_boundary_inner(target_session_id, false, false);
}

fn project_session_boundary_inner(
    target_session_id: Option<&str>,
    retire_history: bool,
    history_ready: bool,
) {
    let target_session_id = target_session_id.unwrap_or_default();
    let previous_session_id = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let next_epoch = atoms::BRIDGE_RESET_COUNTER.get().wrapping_add(1);
    // 标记读取是文件 I/O：放在发布新身份之前，边界中不再有长窗口。
    let mark = crate::kit::quest::marker_for_boundary(target_session_id);
    // 先撤下旧会话历史与视图，再发布新会话身份；任何观察者都不会把旧历史
    // 归到新 session/epoch 上做模式推断。
    acp_events::push_view_models_for_reset();
    // 历史分页浏览与 committed 同生命周期：边界清空浏览器状态与区间索引，上一会话
    // 在途的页响应因此在消费侧与桥接侧都被判为过期（REQ-C01-5、A11）。
    crate::kit::history_paging::reset_browsing_state();
    crate::kit::history_page_consumer::reset_window_paging_state();
    // 只有本连接协商过 V2 才存在 V2 首屏状态；V1/标准连接不触碰它。
    if atoms::HISTORY_V2_CAPABLE.get() {
        if retire_history {
            // best-effort：请求关闭旧窗口后再丢身份；关闭失败不阻塞会话边界。
            let _ = crate::kit::history_v2::consumer::request_close_current();
            crate::kit::history_v2::reset_state();
        } else {
            // 候选 initial 可能失败：不发 close，也保留该会话的暂存登记。
            crate::kit::history_v2::reset_state_preserving_pending(target_session_id);
        }
        crate::kit::history_v2::consumer::reset_consumer_state();
    }
    crate::kit::history_window::clear_window_viewport();
    // 上传图片只在进程内驻留：会话边界清空仓库与编码缓存，避免跨会话泄漏。
    crate::kit::image_view::release_all_uploads();
    crate::kit::quest::reset();
    crate::kit::workspace_switch::reset();

    #[cfg(test)]
    run_boundary_probe();

    // 发布顺序：先 epoch 与模式 atom，最后发布 ACTIVE_SESSION_ID。窗口内
    // session/epoch 不匹配、旧历史已清空，渲染线程只能读到临时 beta，不会 pin/落盘。
    atoms::BRIDGE_RESET_COUNTER.set(next_epoch);
    crate::kit::quest::install_session_boundary(target_session_id, next_epoch, mark, history_ready);
    atoms::ACTIVE_SESSION_ID.set(target_session_id.to_owned());

    // 每次会话边界都从「未标记只读」开始：标记由准入方（`session/resume` 响应）在本次
    // 准入落定后写入，边界本身不知道下一条会话是否可写。
    withdraw_cron_session_state(target_session_id, next_epoch);
    crate::kit::steer_state::session_boundary(target_session_id, next_epoch);
    atoms::FOCUSED_ENTRY.set(None);
    atoms::HISTORY_DETAIL.set(None);
    {
        let state = atoms::ACP_STATE.state();
        let mut state = state.write();
        state.variant = 0;
        state.is_loading = false;
    }
    // 旧会话的 done/error/blocked 不代表新会话；新 turn 开始时会由
    // ExecutionStarted 重新上报 working。
    program_status::publish(ProgramStatus::Idle);
    atoms::INPUT_BUFFER.state().write().clear();
    *atoms::HITL_PENDING.state().write() = None;
    *atoms::ASK_USER_PENDING.state().write() = None;
    atoms::OAUTH_INFO.set(None);
    atoms::OAUTH_SESSION_ID.set(None);
    panel_registry::close_panel(PanelKind::AskUser);

    let popup = *atoms::POPUP_KIND.state().read();
    let session_confirm = atoms::CONFIRM_PAYLOAD
        .state()
        .read()
        .as_ref()
        .is_some_and(|payload| {
            matches!(
                payload.pending_action,
                atoms::ConfirmAction::RejectAskUser { .. }
                    | atoms::ConfirmAction::ThreadSwitch { .. }
            )
        });
    if matches!(
        popup,
        Some(atoms::PopupKind::Hitl | atoms::PopupKind::AskUser | atoms::PopupKind::OAuth)
    ) || (popup == Some(atoms::PopupKind::Confirm) && session_confirm)
    {
        *atoms::POPUP_KIND.state().write() = None;
    }
    if session_confirm {
        *atoms::CONFIRM_PAYLOAD.state().write() = None;
    }

    *atoms::REWIND_PREVIEW.state().write() = None;
    *atoms::REWIND_TARGET_TEXT.state().write() = None;
    *atoms::REWIND_PREVIEW_FINGERPRINT.state().write() = None;
    *atoms::REWIND_BUDGET_STATE.state().write() = atoms::RewindBudgetState::Idle;
    *atoms::REWIND_QUERY_ERROR.state().write() = None;
    *atoms::TODO_ITEMS.state().write() = Vec::new();
    *atoms::GOAL_SNAPSHOT.state().write() = None;
    // 占用展示属于会话：新会话的已保存值由 load 响应重新建立，不能沿用上一会话。
    *atoms::CONTEXT_USAGE.state().write() = None;
    panel_registry::close_panel(PanelKind::Goal);
    if previous_session_id != target_session_id {
        atoms::BG_TASKS.state().write().clear();
        *atoms::BG_TASK_REVISION.state().write() = None;
        atoms::BG_DISPLAY.state().write().clear();
        atoms::BG_AGENT_IDS.state().write().clear();
        atoms::BG_TASK_IDENTITY.state().write().clear();
        atoms::BG_LIVE_DETAIL.state().write().clear();
        *atoms::SELECTED_BG_TASK_ID.state().write() = None;
        crate::kit::panels::subagent_detail::clear_navigation();
        *atoms::SELECTED_WORKFLOW_RUN_ID.state().write() = None;
        panel_registry::close_panel(PanelKind::ShellDetail);
        panel_registry::close_panel(PanelKind::SubAgentDetail);
        panel_registry::close_panel(PanelKind::Workflow);
        panel_registry::close_panel(PanelKind::MermaidDiagram);
        *crate::kit::mermaid::MERMAID_DETAIL.state().write() = None;
        // 详情身份清空后全图任务必须同步失效：在跑的旧结果不能跨会话发布。
        crate::kit::mermaid::invalidate_full();
        crate::kit::mermaid::clear_actions();
        crate::kit::message_area::clear_inline_image_action();
    }
    input_history::reset_history_cursor();
}

/// 会话边界撤下的 Cron 与服务来源状态。
///
/// 会话边界（切换或同号重载）结束上一实例的 Cron 计划快照：列表、读取阶段、
/// 定位请求、操作错误、两个来源错误、能力事实与计划计数都不得跨实例残留。
/// 新实例的资格查询由周期采样重新发起；这里同步撤下旧值，避免边界后仍展示
/// 上一实例的计划。单独成函数便于按同一组状态做隔离测试。
///
/// 整段清场在 Cron 发布临界区内执行并推进发布纪元：一个已通过身份门的在途发布
/// 不能在本函数清空后再写回旧作用域数据。（身份门本身也会因代次变化拒绝它，锁
/// 覆盖的是「已过门、尚未写完」的窗口。）
pub(crate) fn withdraw_cron_session_state(target_session_id: &str, bridge_reset: u64) {
    crate::kit::service_snapshot::withdraw_cron_publications(|| {
        withdraw_cron_session_state_locked(target_session_id, bridge_reset);
    });
}

fn withdraw_cron_session_state_locked(target_session_id: &str, bridge_reset: u64) {
    atoms::CRON_JOBS.state().write().clear();
    let phase = if target_session_id.is_empty() {
        atoms::CronProjectionPhase::Unavailable
    } else {
        atoms::CronProjectionPhase::Loading
    };
    atoms::CRON_PROJECTION.set(atoms::CronProjection {
        phase,
        error: None,
        session_id: target_session_id.to_string(),
        bridge_reset,
    });
    *atoms::CRON_LOCATE_JOB_ID.state().write() = None;
    atoms::CRON_ACTION_ERROR.set(None);
    // 能力事实属于上一实例：新实例的资格由首个查询重新判定。
    crate::kit::service_snapshot::clear_cron_capability_denied();
    atoms::PLUGIN_PROJECTION_ERROR.set(None);
    atoms::MCP_PROJECTION_ERROR.set(None);
    // 计划计数同样属于上一实例的观察值：Status 面板不能在新实例的首个成功快照
    // 到达前显示旧会话的数量。只清本来源字段，其它快照字段保留。
    {
        let handle = atoms::SERVICE_SNAPSHOT.state();
        let stale_counts = {
            let snapshot = handle.read();
            snapshot.cron_total != 0 || snapshot.cron_enabled != 0
        };
        if stale_counts {
            let mut snapshot = handle.write();
            snapshot.cron_total = 0;
            snapshot.cron_enabled = 0;
        }
    }
}

#[cfg(test)]
thread_local! {
    static BOUNDARY_PROBE: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_boundary_probe(probe: Option<Box<dyn FnMut()>>) {
    BOUNDARY_PROBE.with(|slot| *slot.borrow_mut() = probe);
}

#[cfg(test)]
fn run_boundary_probe() {
    BOUNDARY_PROBE.with(|slot| {
        if let Some(probe) = slot.borrow_mut().as_mut() {
            probe();
        }
    });
}

#[cfg(test)]
#[path = "session_boundary_test.rs"]
mod tests;
