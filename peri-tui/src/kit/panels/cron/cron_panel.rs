//! ratatui-kit CronPanel component.
//!
//! Session-scoped Cron projection and ACP operations.

use super::actions;

use ratatui_kit::crossterm::event::Event;
use ratatui_kit::crossterm::event::KeyCode;
use ratatui_kit::crossterm::event::KeyEventKind;
use ratatui_kit::crossterm::event::KeyModifiers;
use ratatui_kit::crossterm::event::MouseButton;
use ratatui_kit::crossterm::event::MouseEventKind;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::style::Stylize;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use ratatui_kit::ratatui::widgets::Paragraph;

use crate::app::panel_types::PanelKind;
use crate::i18n;

use fluent_bundle::FluentValue;
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::list::ListMetrics;
use peri_tui_components::list::ListViewport;
use peri_tui_components::panel_mouse::AreaTracker;

/// cron 动作方法名（host 侧 ACP 方法）。
pub(super) const CRON_TOGGLE_METHOD: &str = "cron/toggle";
pub(super) const CRON_REMOVE_METHOD: &str = "cron/remove";

/// 每个任务占据的行数：标签行、prompt 摘要行、next fire 行（缺失时占位空行）。
pub(super) const ITEM_ROWS: u16 = 3;

/// 列表行度量：header = 统计行（列表非空才渲染）+ 提示/确认行 + 错误行，
/// 其后每项 [`ITEM_ROWS`] 行，无 footer（空列表的两行提示文案落在列表区域，
/// 但 `item_count == 0` 时不参与命中）。
///
/// 绘制与鼠标命中都取本函数的结果，空列表少一行统计行不会让两者错位。
#[must_use]
pub(super) fn list_metrics(jobs_empty: bool) -> ListMetrics {
    ListMetrics::new(if jobs_empty { 2 } else { 3 }, ITEM_ROWS, 0)
}

#[component]
pub fn CronPanel(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let selected = hooks.use_state(|| 0usize);
    let action_gates = hooks.use_state(actions::ActionGates::default);
    // 待删任务的稳定身份（job.id）；None = 不在确认模式。
    // 进入确认时固定 id，确认执行按 id 定位——确认期间列表刷新/重排不会把删除落到别的任务。
    let confirm_delete = hooks.use_state(|| Option::<String>::None);
    let session = hooks.use_atom(&crate::kit::atoms::ACTIVE_SESSION_ID);
    let reset = hooks.use_atom(&crate::kit::atoms::BRIDGE_RESET_COUNTER);
    let action_scope =
        crate::application::operations::OperationScope::new(session.read().clone(), *reset.read());
    // 会话实例变化（切换或**同号重载**）时清空本面板的局部选择：上一实例的选中下标
    // 与待删目标都指向旧列表，重载后列表内容可能完全不同。动作门同样在此撤销。
    hooks.use_effect(
        {
            let scope = action_scope.clone();
            move || {
                actions::reset_scope(&mut action_gates.write(), scope);
                *selected.write() = 0;
                *confirm_delete.write() = None;
            }
        },
        action_scope.clone(),
    );
    // 外部滚动状态——面板滚轮仲裁（panel_scroll.rs）驱动，统一 3 行/格
    let sv = hooks.use_state(ScrollViewState::default);

    // S6c: 订阅 CRON_JOBS atom——后台 service_snapshot 2s 派生一次
    let jobs_store = hooks.use_atom(&CRON_JOBS);
    let _ = hooks.use_atom(&LANG_VERSION);
    let projection_error = hooks.use_atom(&SERVICE_PROJECTION_ERROR);
    let action_error = hooks.use_atom(&CRON_ACTION_ERROR);
    let cron_projection = hooks.use_atom(&CRON_PROJECTION);
    let projection = cron_projection.read().clone();
    // 列表与来源作用域同源：读取阶段描述的是某个会话实例的观察值，列表也只在来源
    // 连续时展示。边界撤下与发布临界区已覆盖主要窗口，这里再加一道渲染侧校验，
    // 保证「文案说旧值不算数、列表却继续可操作」不会重新出现。
    let in_scope = projection.is_same_scope(&session.read().clone(), *reset.read());
    let jobs: Vec<CronJobSummary> = if in_scope {
        jobs_store.read().clone()
    } else {
        Vec::new()
    };
    // 读取失败后保留的只读值：只能查看/定位与重新读取，不能启停或删除。
    let read_only = phase_is_read_only(&projection, &session.read().clone(), *reset.read());

    // 底部任务区的「查看」请求：按完整 ID 定位一次，不改变启停状态。
    // 请求是消费型：定位成功或目标消失后清空，同一请求不会在后续重绘里重复生效。
    let locate = hooks.use_atom(&CRON_LOCATE_JOB_ID);
    let locate_id = locate.read().clone();
    let job_ids: Vec<String> = jobs.iter().map(|job| job.id.clone()).collect();
    hooks.use_effect(
        {
            let job_ids = job_ids.clone();
            let locate_id = locate_id.clone();
            move || {
                let Some(id) = locate_id else {
                    return;
                };
                CRON_LOCATE_JOB_ID.set(None);
                match job_ids.iter().position(|job_id| job_id == &id) {
                    Some(index) => {
                        // 待确认的删除目标不是本次定位的计划就撤销：列表重排后
                        // 下标可能恰好不变，不能只看选中位置。定位同一条计划时保留。
                        let armed_for_other = confirm_delete
                            .read()
                            .as_deref()
                            .is_some_and(|armed| armed != id);
                        if armed_for_other {
                            *confirm_delete.write() = None;
                        }
                        *selected.write() = index;
                    }
                    None => notify_locate_target_missing(&id),
                }
            }
        },
        (locate_id, job_ids),
    );

    // 面板绘制区域（上一帧）——鼠标行号反推与滚轮仲裁注册共用这一份区域。
    let area = hooks.use_hook(AreaTracker::new).rect;
    // 列表视口：绘制（window）与鼠标命中（hit_layout）共用同一实例，可见项数由面板
    // 内容区行数推导——面板高度随终端变化时两者一起变化，不再写死可见项常量。
    let (_term_w, term_h) = hooks.use_terminal_size();
    let viewport = ListViewport::for_content_rows(
        crate::kit::panels::shared::list::content_rows(area, term_h),
        list_metrics(jobs.is_empty()),
        jobs.len(),
        *selected.read(),
    );

    // 事件闭包另持一份列表副本（与渲染端共用同一 atom 快照）
    let jobs_for_events = jobs.clone();
    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::Normal,
        EventOptions { hit_test: true },
        move |event| {
            handle_cron_event(
                event,
                &CronEventCtx {
                    area,
                    selected,
                    confirm_delete,
                    action_gates,
                    action_scope: action_scope.clone(),
                    viewport,
                    jobs: &jobs_for_events,
                    read_only,
                },
            )
        },
    );

    #[cfg(test)]
    tests::visit_mounted_panel(tests::MountedPanel {
        selected,
        confirm_delete,
        action_gates,
    });

    let sel = *selected.read();
    let is_confirming = confirm_delete.read().is_some();

    let enabled_count = jobs.iter().filter(|e| e.enabled).count();
    let mut lines: Vec<Line<'_>> = Vec::new();
    let phase_notice = cron_phase_notice(&projection, &session.read().clone(), *reset.read());
    let mut errors: Vec<String> = [projection_error.read().clone(), action_error.read().clone()]
        .into_iter()
        .flatten()
        .collect();
    // 列表非空时把本来源读取状态写进错误行；列表为空时状态行单独占用列表区，
    // 「读取中/不可用/失败」不会被写成「暂未配置」。
    if !jobs.is_empty()
        && let Some(notice) = &phase_notice
    {
        errors.push(notice.clone());
    }

    // Stats line
    if !jobs.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            i18n::tr_args(
                "panel-cron-stats",
                &[
                    (
                        "configured".to_string(),
                        FluentValue::from(jobs.len() as i64),
                    ),
                    (
                        "enabled".to_string(),
                        FluentValue::from(enabled_count as i64),
                    ),
                ],
            ),
            Style::new()
                .fg(theme_def.read().semantic.text.primary)
                .bold(),
        )]));
    }

    // Hint / confirm-delete line
    if is_confirming {
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-cron-confirm-hint"),
            Style::new().fg(theme_def.read().semantic.status.warning),
        )]));
    } else if read_only {
        // 过期只读列表：导航与查看可用，启停/删除不可用。
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-cron-read-only-hint"),
            Style::new().fg(theme_def.read().semantic.status.warning),
        )]));
    } else {
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-cron-nav-hint"),
            Style::new().fg(theme_def.read().semantic.text.muted),
        )]));
    }
    lines.push(Line::from(Span::styled(
        errors.join("; "),
        Style::new().fg(theme_def.read().semantic.status.warning),
    )));

    // Task list
    if jobs.is_empty() {
        if let Some(notice) = phase_notice {
            lines.push(Line::from(vec![Span::styled(
                notice,
                Style::new().fg(theme_def.read().semantic.status.warning),
            )]));
        } else {
            lines.push(Line::from(vec![Span::styled(
                i18n::tr("panel-cron-empty"),
                Style::new().fg(theme_def.read().semantic.text.muted),
            )]));
            lines.push(Line::from(vec![Span::styled(
                i18n::tr("panel-cron-empty-hint"),
                Style::new().fg(theme_def.read().semantic.text.muted),
            )]));
        }
    } else {
        for (i, entry) in viewport.window(&jobs) {
            let is_selected = i == sel;
            let cursor = if is_selected { ">" } else { " " };
            let name_style = if is_selected {
                Style::new()
                    .fg(theme_def.read().component.panel.title)
                    .bold()
            } else {
                Style::new().fg(theme_def.read().semantic.text.primary)
            };
            let enabled_label = if entry.enabled {
                i18n::tr("panel-cron-status-on")
            } else {
                i18n::tr("panel-cron-status-off")
            };
            let enabled_style = if entry.enabled {
                Style::new().fg(theme_def.read().semantic.status.success)
            } else {
                Style::new().fg(theme_def.read().semantic.text.muted)
            };

            // Label line: cursor + num + schedule + [ON/OFF]
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {} {}. {} ", cursor, i + 1, entry.expression),
                    name_style,
                ),
                Span::styled(
                    i18n::tr_args(
                        "panel-cron-status-format",
                        &[("status".to_string(), FluentValue::from(enabled_label))],
                    ),
                    enabled_style,
                ),
            ]));

            // Detail line: prompt summary (indented)
            let prompt_summary: String = entry
                .prompt
                .chars()
                .take(50)
                .chain(if entry.prompt.chars().count() > 50 {
                    Some('…')
                } else {
                    None
                })
                .collect();
            lines.push(Line::from(vec![Span::styled(
                format!("     {}", prompt_summary),
                Style::new().fg(theme_def.read().semantic.text.primary),
            )]));

            // Next fire timestamp（暂停项不贡献下次时间，残留 next_fire 不展示）
            if let Some(next) = entry.enabled.then_some(entry.next_fire).flatten() {
                let ts = crate::kit::cron_format::format_plan_time(next);
                lines.push(Line::from(vec![Span::styled(
                    i18n::tr_args(
                        "panel-cron-next-fire",
                        &[("time".to_string(), FluentValue::from(ts))],
                    ),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                )]));
            } else {
                // next_fire 缺失时占位空行，保证每项固定 3 行（视口计算依赖）
                lines.push(Line::from(""));
            }
        }
    }

    let content = if lines.is_empty() {
        Paragraph::new(
            Line::from(i18n::tr("common-empty")).fg(theme_def.read().semantic.text.muted),
        )
    } else {
        Paragraph::new(ratatui::text::Text::from(lines))
    };

    // 面板滚轮仲裁注册（每帧覆盖写入；区域与列表命中同源——都由 AreaTracker 的
    // 上一帧区域提供，首帧尚未测量时为 0 尺寸，与 `use_previous_size()` 的首帧
    // `Rect::default()` 等价，但少了第二份区域来源）。
    crate::kit::panel_scroll::register_panel_scroll(PanelKind::Cron, area.unwrap_or_default(), sv);

    panel_shell!(PanelKind::Cron, {
            ScrollView(
                scrollbars: crate::kit::panel_registry::clean_scrollbars(),
                state: Some(sv),
                width: Constraint::Fill(1),
                height: Constraint::Fill(1),
            ) {
                Text(text: content)
            }
    })
}

/// 提示「过期只读列表不能变更」：动作不派发，但用户必须看到原因。
pub(super) fn notify_read_only() {
    *NOTIFICATION.state().write() = Some(Notification {
        message: i18n::tr("panel-cron-read-only-action"),
        until: peri_time::monotonic_now() + std::time::Duration::from_secs(2),
    });
}

/// 提示「确认的删除目标已消失」——走跨面板的确认目标守卫文案。
///
/// 确认期间列表刷新使目标不在列表里时，本次删除不执行（删除不可逆，不回退为按下标
/// 取「现在这一项」）；这是一次被放弃的操作，必须让用户看到，不能只留日志。
pub(super) fn notify_delete_target_missing(job_id: &str) {
    *NOTIFICATION.state().write() = Some(Notification {
        message: i18n::tr_args(
            "app-confirm-target-missing",
            &[("target".to_string(), FluentValue::from(job_id))],
        ),
        until: peri_time::monotonic_now() + std::time::Duration::from_secs(2),
    });
}

/// 提示「要查看的计划已消失」：底部任务区按 ID 定位时，列表在点击与挂载之间更新。
///
/// 查看本身不改变启停，但目标消失后不能把高亮落到同位置的新计划上。
pub(super) fn notify_locate_target_missing(job_id: &str) {
    *NOTIFICATION.state().write() = Some(Notification {
        message: i18n::tr_args(
            "bg-task-cron-target-gone",
            &[("target".to_string(), FluentValue::from(job_id))],
        ),
        until: peri_time::monotonic_now() + std::time::Duration::from_secs(2),
    });
}

/// 本来源的读取状态文案；来源不连续（不是当前会话实例）时不描述旧快照。
fn cron_phase_notice(
    projection: &CronProjection,
    session_id: &str,
    bridge_reset: u64,
) -> Option<String> {
    if !projection.is_same_scope(session_id, bridge_reset) {
        return None;
    }
    let detail = projection
        .error
        .clone()
        .unwrap_or_else(|| i18n::tr("bg-task-cron-stale-reason"));
    match projection.phase {
        CronProjectionPhase::Ready => None,
        CronProjectionPhase::Loading => Some(i18n::tr("panel-cron-loading")),
        CronProjectionPhase::Unavailable => Some(i18n::tr("panel-cron-unavailable")),
        CronProjectionPhase::Failed => Some(i18n::tr_args(
            "panel-cron-failed",
            &[("detail".to_string(), FluentValue::from(detail))],
        )),
        CronProjectionPhase::Stale => Some(i18n::tr_args(
            "panel-cron-stale",
            &[("detail".to_string(), FluentValue::from(detail))],
        )),
    }
}

/// 当前列表是否只能只读：同一会话实例的读取失败后保留值（`Stale`）。
pub(super) fn phase_is_read_only(
    projection: &CronProjection,
    session_id: &str,
    bridge_reset: u64,
) -> bool {
    projection.is_same_scope(session_id, bridge_reset)
        && projection.phase == CronProjectionPhase::Stale
}

/// 面板事件处理——判定集中在这里，组件只做注册；测试可经挂载探针取真实句柄后直接投喂。
pub(super) fn handle_cron_event(event: Event, ctx: &CronEventCtx<'_>) -> EventResult {
    handle_cron_event_with(event, ctx, |method, id| {
        actions::dispatch(method, id, ctx.action_scope.clone(), ctx.action_gates);
    })
}

/// 事件判定本体：动作出口注入（生产路径 = `actions::dispatch`，测试 = 捕获闭包），
/// 使「对哪个 id 做什么」可断言而不触发真实 RPC（仿 `config::toggle_beta_flag_with`）。
pub(super) fn handle_cron_event_with(
    event: Event,
    ctx: &CronEventCtx<'_>,
    action: impl Fn(&'static str, &str),
) -> EventResult {
    // 鼠标：区域内左键点击 = 选中该项并执行 Enter 动作（click as enter）
    if let Event::Mouse(mouse) = event {
        // 确认删除模式：点击不触发 toggle（防止误删），仅消费事件
        if ctx.confirm_delete.read().is_none()
            && let Some(area) = ctx.area
            && !peri_tui_components::panel_mouse::is_scrollbar_column(&mouse, area)
            && let Some(idx) =
                peri_tui_components::panel_mouse::hit_item(&mouse, area, ctx.viewport.hit_layout())
        {
            *ctx.selected.write() = idx;
            // 过期只读列表：点击只移动选中项，不派发启停。
            if ctx.read_only {
                notify_read_only();
                return EventResult::Consumed;
            }
            // 目标取自与命中布局同一份列表快照，避免命中行与待执行目标错位
            if let Some(job) = ctx.jobs.get(idx) {
                action(CRON_TOGGLE_METHOD, &job.id);
            }
            return EventResult::Consumed;
        }
        return match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => EventResult::Consumed,
            _ => EventResult::Ignored,
        };
    }
    let Event::Key(key) = event else {
        return EventResult::Ignored;
    };
    if key.kind != KeyEventKind::Press {
        return EventResult::Ignored;
    }

    // Confirm-delete mode: Enter confirms, Esc cancels, others cancel
    let confirm_target = ctx.confirm_delete.read().clone();
    if let Some(target) = confirm_target {
        match key.code {
            KeyCode::Enter => {
                // 目标按确认时捕获的 id 定位，不再按当前下标重取。
                // 完成门：确认态在本分支内一次性清除——同一次确认不会被重复 Enter 连发删除
                // （第二次 Enter 落到普通模式的 toggle，不会再次 remove）。
                if ctx.read_only {
                    // 过期只读列表：即使确认是在成功快照时打开的，也不基于旧值删除。
                    notify_read_only();
                } else if ctx.jobs.iter().any(|job| job.id == target) {
                    action(CRON_REMOVE_METHOD, &target);
                } else {
                    // 目标已不在列表里（刷新/已被别处删除）：放弃本次删除并退出确认模式。
                    // 删除不可逆，按下标改删「现在这一项」正是要修掉的漂移缺陷。
                    tracing::warn!(
                        target: "cron-panel",
                        job_id = %target,
                        "confirm target no longer in list, delete skipped"
                    );
                    notify_delete_target_missing(&target);
                }
                *ctx.confirm_delete.write() = None;
            }
            KeyCode::Esc => {
                *ctx.confirm_delete.write() = None;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return EventResult::Ignored;
            }
            _ => {
                *ctx.confirm_delete.write() = None;
            }
        }
        return EventResult::Consumed;
    }

    match key.code {
        KeyCode::Esc => {
            close_panel();
        }
        KeyCode::Up => {
            let mut s = ctx.selected.write();
            *s = peri_tui_components::list_nav::previous_selection(*s);
        }
        KeyCode::Down => {
            let mut s = ctx.selected.write();
            if !ctx.jobs.is_empty() {
                *s = peri_tui_components::list_nav::next_selection(*s, ctx.jobs.len());
            }
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            if ctx.read_only {
                notify_read_only();
            } else {
                let sel = *ctx.selected.read();
                if let Some(job) = ctx.jobs.get(sel) {
                    action(CRON_TOGGLE_METHOD, &job.id);
                }
            }
        }
        KeyCode::Char('d') => {
            if ctx.read_only {
                notify_read_only();
            } else {
                // 进入确认模式即固定目标身份（列表为空或选中项越界时不进入）
                let sel = *ctx.selected.read();
                if let Some(job) = ctx.jobs.get(sel) {
                    *ctx.confirm_delete.write() = Some(job.id.clone());
                }
            }
        }
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return EventResult::Ignored;
        }
        _ => {}
    }
    EventResult::Consumed
}

/// 事件处理上下文：本帧视口 + 面板句柄 + 列表快照。
///
/// `State<T>` 无公开构造 API，只能从组件挂载取得；集中成一个结构体，事件入口
/// 签名不再随状态/视口增长（渲染与鼠标命中必须共用同一个 `viewport`）。
pub(super) struct CronEventCtx<'label> {
    pub(super) area: Option<Rect>,
    pub(super) selected: State<usize>,
    /// 待删任务的稳定身份（job.id）；None = 不在确认模式
    pub(super) confirm_delete: State<Option<String>>,
    pub(super) action_gates: State<actions::ActionGates>,
    pub(super) action_scope: crate::application::operations::OperationScope,
    pub(super) viewport: ListViewport,
    pub(super) jobs: &'label [CronJobSummary],
    /// 读取失败后保留的过期只读列表：只允许查看/定位，禁止启停与删除。
    pub(super) read_only: bool,
}

pub(super) fn close_panel() {
    // I19-A: 弹栈而非清空整个栈，避免同时打开多个不同组面板时关闭一个会全部关闭
    crate::kit::panel_registry::close_active_panel();
}

use crate::kit::atoms::CRON_ACTION_ERROR;

use crate::kit::atoms::CRON_JOBS;

use crate::kit::atoms::CRON_LOCATE_JOB_ID;

use crate::kit::atoms::CRON_PROJECTION;

use crate::kit::atoms::CronJobSummary;

use crate::kit::atoms::CronProjection;

use crate::kit::atoms::CronProjectionPhase;

use crate::kit::atoms::LANG_VERSION;

use crate::kit::atoms::NOTIFICATION;

use crate::kit::atoms::Notification;

use crate::kit::atoms::SERVICE_PROJECTION_ERROR;

#[cfg(test)]
use super::tests;
