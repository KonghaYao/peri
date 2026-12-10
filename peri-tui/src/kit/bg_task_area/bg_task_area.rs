//! 后台任务显示区域组件。
//!
//! 位于 AppShell 根层 StatusBar 下方，逐行展示两部分：
//! - 执行行：每行一个活跃的 bg subagent / bg shell / workflow / 通用 MCP 任务，
//!   格式 `● coder  修改文档  2m15s`；
//! - 计划行：会话 Cron 计划（逐条或合并摘要）与读取状态，格式
//!   `◷ Cron  */5 * * * * · 已启用 · 下次 12-10 09:45 UTC+8`。
//!
//! 两部分分开生成行，计数也各自计算：计划不进入 `BG_DISPLAY`，不改变忙闲、锁、
//! 唤醒或取消资格。全部行在高度预算内生成，空态高度 0。

use super::status_symbol;
use crate::kit::atoms;

use crate::kit::bg_task_area::rows;
use crate::kit::bg_task_area::rows::BottomRow;
use crate::kit::bg_task_area::rows::CronNotice;
use crate::kit::bg_task_click::BgTaskLineHit;
use crate::kit::cron_format;
use crate::kit::mouse_router;
use peri_theme::atoms::THEME_ATOM;
use ratatui_kit::crossterm::event::Event;
use ratatui_kit::crossterm::event::MouseButton;
use ratatui_kit::crossterm::event::MouseEventKind;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::layout::Direction;
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::style::Color;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use ratatui_kit::ratatui::widgets::Paragraph;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// 组件最近一次完成绘制的区域（共享句柄）。
///
/// [Why 共享句柄而非值拷贝] 组件的 `update` 早于本帧 `draw`：update 期读到的值属于
/// 上一帧，而事件在最近一帧 draw 之后才分发。把 draw 回填的区域放进共享 cell，事件
/// 闭包在触发时读取「用户此刻看到的那一帧」的几何，显示与命中不再相差一帧。
#[derive(Clone)]
struct LiveArea {
    cell: Rc<Cell<Option<Rect>>>,
}

impl LiveArea {
    fn new() -> Self {
        Self {
            cell: Rc::new(Cell::new(None)),
        }
    }
}

impl Hook for LiveArea {
    fn pre_component_draw(&mut self, drawer: &mut ComponentDrawer) {
        self.cell.set(Some(drawer.area));
    }
}

/// `Instant::duration_since()` 的安全包装。
/// 当 `earlier > later` 时返回 Duration::ZERO，避免 panic。
pub(super) fn safe_elapsed(later: Instant, earlier: Instant) -> Duration {
    if later >= earlier {
        later.duration_since(earlier)
    } else {
        Duration::ZERO
    }
}

/// 计划行与状态行的主题色（只做前景色，状态另有文字与符号区分）。
#[derive(Clone, Copy)]
struct CronRowColors {
    label: Color,
    muted: Color,
    active: Color,
    warning: Color,
    error: Color,
}

/// 底部区域布局输入：由 AppShell 按终端高度与 transcript 网格推导。
///
/// 高度预算与行宽作为 props 传入，组件不再自行猜测终端尺寸：绘制、命中与
/// 空间回收都消费同一份预算。
#[derive(Default, Props)]
pub struct BgTaskAreaProps {
    /// 带内单行最大宽度（`GridSpec::line_width`）。
    pub max_width: usize,
    /// 本次可用的总行数；0 表示回收全部高度。
    pub max_height: u16,
    /// 与输入预算共用的本帧时刻；`None` 时组件自行采样（独立挂载/测试）。
    pub now: Option<Instant>,
}

#[component]
pub fn BgTaskArea(props: &BgTaskAreaProps, mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let max_width = props.max_width;
    let budget = props.max_height;
    let display = hooks.use_atom(&atoms::BG_DISPLAY);
    let cron_jobs = hooks.use_atom(&atoms::CRON_JOBS);
    let cron_projection = hooks.use_atom(&atoms::CRON_PROJECTION);
    let session = hooks.use_atom(&atoms::ACTIVE_SESSION_ID);
    let _reset = hooks.use_atom(&atoms::BRIDGE_RESET_COUNTER);
    let _lang = hooks.use_atom(&atoms::LANG_VERSION);
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let _heartbeat = hooks.use_atom(&atoms::RENDER_HEARTBEAT);

    // [§3.1] 居中带由 AppShell 的 `CenterBand` 包装在 draw 期收窄——与
    // transcript / composer / 状态栏同宽；行命中以**最近完成帧**的区域为基准，
    // 行文本按带宽截断/填充（宽度由 props 提供）。
    //
    // [Why 不是 AreaTracker 的值拷贝] 值拷贝在 update 期读到的是上一帧区域，而
    // 底部区域的高度（因此 y）随计划行数变化：用旧区域 + 当帧行计划会让高度变化帧
    // 的命中整体错位。事件在最近一帧 draw 之后分发，事件期读取同一份绘制回填值，
    // 显示与命中共用同一份几何。
    let live_area = hooks.use_hook(LiveArea::new);
    let drawn_area = live_area.cell.clone();
    #[cfg(test)]
    let probe_area = live_area.cell.clone();
    let line_hits = hooks.use_state(Arc::<Vec<BgTaskLineHit>>::default);

    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        let Event::Mouse(mouse) = event else {
            return EventResult::Ignored;
        };
        let hits = line_hits.read().clone();
        handle_mouse_click(drawn_area.get(), &hits, &mouse)
    });

    let entries = display.read().clone();
    let jobs = cron_jobs.read().clone();
    let projection = cron_projection.read().clone();
    let session_id = session.read().clone();
    let bridge_reset = atoms::BRIDGE_RESET_COUNTER.get();
    let theme = theme_def.read();
    let colors = CronRowColors {
        label: theme.semantic.text.muted,
        muted: theme.semantic.text.muted,
        active: theme.semantic.status.success,
        warning: theme.semantic.status.warning,
        error: theme.semantic.status.error,
    };

    let now = props.now.unwrap_or_else(peri_time::monotonic_now);

    let active = crate::kit::bg_task_click::visible_bg_display_entries(&entries, now);
    let sorted = crate::kit::bg_task_click::sort_bg_display_rows(active);

    // 行宽 = 带内单行最大宽度（跳过最右留白列）——耗时列右对齐到带右缘，
    // 与 transcript 的 metadata 落点一致。
    let plan = rows::plan_bottom_rows(
        sorted.len(),
        &projection,
        &jobs,
        &session_id,
        bridge_reset,
        budget,
    );

    let lines: Vec<Line<'static>> = plan
        .iter()
        .map(|row| match row {
            BottomRow::Execution { sorted_index } => sorted
                .get(*sorted_index)
                .map(|entry| render_entry_line(entry, now, max_width))
                .unwrap_or_default(),
            _ => render_cron_row(row, &jobs, colors, max_width),
        })
        .collect();

    let height = lines.len() as u16;

    // 热区只存行序与稳定目标；绝对行在事件期按最近完成帧区域推导（见事件处理）。
    // 首帧尚未绘制时事件闭包拿不到区域，命中自然为空。
    *line_hits.write_no_update() = Arc::new(crate::kit::bg_task_click::build_bg_task_line_hits(
        &plan, &sorted, &jobs,
    ));
    #[cfg(test)]
    visit_mounted_area(MountedBottomArea {
        area: probe_area,
        hits: line_hits,
    });

    element! {
        View(
            flex_direction: Direction::Vertical,
            width: Constraint::Fill(1),
            height: Constraint::Length(height),
        ) {
            Text(text: Paragraph::new(lines))
        }
    }
}

/// 底部区域的鼠标左键处理：命中、遮挡、目标复核与路由的唯一链路。
///
/// 组件事件闭包只负责取「最近完成帧」的区域与当前热区表；测试可注入同一对照，
/// 覆盖「鼠标事件 → hit → route → 打开面板/定位」而无需真实 PTY。
pub(crate) fn handle_mouse_click(
    area: Option<Rect>,
    hits: &[BgTaskLineHit],
    mouse: &ratatui_kit::crossterm::event::MouseEvent,
) -> EventResult {
    if mouse.kind != MouseEventKind::Up(MouseButton::Left) {
        return EventResult::Ignored;
    }
    let Some(area) = area else {
        return EventResult::Ignored;
    };
    let Some(hit) =
        crate::kit::bg_task_click::hit_test_bg_task_line(hits, area, mouse.column, mouse.row)
    else {
        return EventResult::Ignored;
    };
    if !mouse_router::bg_bar_click_allowed(true) {
        return EventResult::Ignored;
    }
    // 动作执行前按稳定身份复核目标：行序变化不影响定位，目标消失则不动新项。
    let Some(route) = crate::kit::bg_task_click::route_row_target(&hit.target) else {
        return EventResult::Ignored;
    };
    crate::kit::bg_task_click::apply_bg_task_click_route(route);
    EventResult::Consumed
}

/// 渲染计划行/摘要/状态行：`◷ Cron  <body>`，按列宽截断 body。
fn render_cron_row(
    row: &BottomRow,
    jobs: &[atoms::CronJobSummary],
    colors: CronRowColors,
    max_width: usize,
) -> Line<'static> {
    let prefix_width = 1 + 1 + UnicodeWidthStr::width("Cron") + 2;
    let available = max_width.saturating_sub(prefix_width);
    let (symbol, color, body) = match row {
        BottomRow::CronPlan { job_index, stale } => {
            let Some(job) = jobs.get(*job_index) else {
                return Line::default();
            };
            let mut body = format!("{} · {}", job.expression, enabled_label(job.enabled));
            if job.enabled {
                body.push_str(" · ");
                body.push_str(&next_label(job.next_fire));
            }
            if *stale {
                body.push_str(" · ");
                body.push_str(&crate::i18n::tr("bg-task-cron-stale-mark"));
            }
            (
                status_symbol::PLAN,
                if job.enabled {
                    colors.active
                } else {
                    colors.muted
                },
                body,
            )
        }
        BottomRow::CronSummary {
            total,
            enabled,
            paused,
            next,
            stale,
        } => {
            let mut parts = Vec::new();
            if *total == 0 {
                parts.push(crate::i18n::tr("bg-task-cron-empty"));
            } else {
                parts.push(crate::i18n::tr_args(
                    "bg-task-cron-enabled-count",
                    &[(
                        "count".into(),
                        fluent_bundle::FluentValue::from(*enabled as i64),
                    )],
                ));
                if *paused > 0 {
                    parts.push(crate::i18n::tr_args(
                        "bg-task-cron-paused-count",
                        &[(
                            "count".into(),
                            fluent_bundle::FluentValue::from(*paused as i64),
                        )],
                    ));
                }
                if let Some(next) = next {
                    parts.push(next_label(Some(*next)));
                }
            }
            if *stale {
                parts.push(crate::i18n::tr("bg-task-cron-stale-mark"));
            }
            let color = if *stale { colors.warning } else { colors.label };
            (status_symbol::PLAN, color, parts.join(" · "))
        }
        BottomRow::CronNotice { notice } => match notice {
            CronNotice::Loading => (
                status_symbol::PLAN,
                colors.muted,
                crate::i18n::tr("bg-task-cron-loading"),
            ),
            CronNotice::Unavailable => (
                status_symbol::PLAN,
                colors.muted,
                crate::i18n::tr("bg-task-cron-unavailable"),
            ),
            CronNotice::Failed { detail } => (
                status_symbol::ERROR,
                colors.error,
                with_retry(crate::i18n::tr_args(
                    "bg-task-cron-failed",
                    &[(
                        "detail".into(),
                        fluent_bundle::FluentValue::from(detail.clone()),
                    )],
                )),
            ),
            CronNotice::Stale { detail } => (
                status_symbol::PLAN,
                colors.warning,
                with_retry(crate::i18n::tr_args(
                    "bg-task-cron-stale",
                    &[(
                        "detail".into(),
                        fluent_bundle::FluentValue::from(detail.clone()),
                    )],
                )),
            ),
        },
        BottomRow::Execution { .. } => return Line::default(),
    };
    let body = truncate_desc(&body, available);
    let body_wide = UnicodeWidthStr::width(body.as_str());
    let pad_len = available.saturating_sub(body_wide);
    let mut spans = vec![
        Span::styled(symbol.to_string(), Style::default().fg(color)),
        Span::raw(" "),
        Span::styled(
            "Cron".to_string(),
            Style::default()
                .fg(colors.muted)
                .add_modifier(ratatui::style::Modifier::DIM),
        ),
        Span::raw("  "),
        Span::raw(body),
    ];
    if pad_len > 0 {
        spans.push(Span::raw(" ".repeat(pad_len)));
    }
    Line::from(spans)
}

fn enabled_label(enabled: bool) -> String {
    crate::i18n::tr(if enabled {
        "bg-task-cron-enabled"
    } else {
        "bg-task-cron-paused"
    })
}

fn next_label(next: Option<chrono::DateTime<chrono::Utc>>) -> String {
    match next {
        Some(next) => crate::i18n::tr_args(
            "bg-task-cron-next",
            &[(
                "time".into(),
                fluent_bundle::FluentValue::from(cron_format::format_plan_time(next)),
            )],
        ),
        None => crate::i18n::tr("bg-task-cron-no-next"),
    }
}

fn with_retry(message: String) -> String {
    format!("{message} · {}", crate::i18n::tr("bg-task-cron-retry"))
}

/// 渲染单行：`● coder  修改文档                         2m15s`
pub(super) fn render_entry_line(
    entry: &BgDisplayEntry,
    now: Instant,
    max_width: usize,
) -> Line<'static> {
    // 1. 耗时
    let time_str = elapsed_str(entry, now);
    let time_wide = UnicodeWidthStr::width(time_str.as_str());

    // 2. 前缀宽度：符号(1) + 空格(1) + agent_type + 空格(2)
    let agent_wide = UnicodeWidthStr::width(entry.agent_type.as_str());
    let prefix_width = 1 + 1 + agent_wide + 2;

    // 3. desc 可用宽度 = 终端宽 - 前缀 - 时间（至少留 1 列间距）
    let desc_available = max_width
        .saturating_sub(prefix_width)
        .saturating_sub(time_wide)
        .saturating_sub(1);
    let desc_text = truncate_desc(&entry.desc, desc_available);

    // 4. 左侧实际宽度
    let desc_wide = UnicodeWidthStr::width(desc_text.as_str());
    let left_wide = prefix_width + desc_wide;

    // 5. 填充空格推到右侧
    let pad_len = max_width
        .saturating_sub(left_wide)
        .saturating_sub(time_wide);

    let (symbol, color) = entry_symbol_color(entry);

    let mut spans = vec![
        Span::styled(symbol.to_string(), Style::default().fg(color)),
        Span::raw(" "),
        Span::styled(
            entry.agent_type.to_string(),
            Style::default()
                .fg(Color::Gray)
                .add_modifier(ratatui::style::Modifier::DIM),
        ),
        Span::raw("  "),
        Span::raw(desc_text),
    ];

    if pad_len > 0 {
        spans.push(Span::raw(" ".repeat(pad_len)));
    }

    spans.push(Span::styled(
        time_str,
        Style::default()
            .fg(Color::Gray)
            .add_modifier(ratatui::style::Modifier::DIM),
    ));

    Line::from(spans)
}

/// 计算条目的耗时字符串（安全版本）
pub(crate) fn elapsed_str(entry: &BgDisplayEntry, now: Instant) -> String {
    let elapsed = if entry.is_active {
        safe_elapsed(now, entry.created_at)
    } else {
        // 已完成：显示总运行时长
        entry
            .completed_at
            .and_then(|t| {
                if t >= entry.created_at {
                    Some(t.duration_since(entry.created_at))
                } else {
                    None
                }
            })
            .unwrap_or_default()
    };
    format_elapsed(elapsed)
}

/// CJK 安全的 desc 截断：超宽时尾部加 "…"
pub(super) fn truncate_desc(desc: &str, max_wide: usize) -> String {
    if max_wide == 0 {
        return String::new();
    }
    let full_wide = UnicodeWidthStr::width(desc);
    if full_wide <= max_wide {
        return desc.to_string();
    }

    // 预留 "…" 的宽度（2 列）
    let ellipsis = "\u{2026}"; // …
    let body_max = max_wide.saturating_sub(2);

    let mut accumulated: usize = 0;
    let mut chars: Vec<char> = Vec::new();
    for ch in desc.chars() {
        let ch_wide = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if accumulated + ch_wide > body_max {
            break;
        }
        chars.push(ch);
        accumulated += ch_wide;
    }
    let mut s: String = chars.into_iter().collect();
    s.push_str(ellipsis);
    s
}

/// 格式化为紧凑形式：`Xs` / `XmXs` / `XhXm`
pub(super) fn format_elapsed(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// 判定条目的状态符号和颜色
#[must_use]
pub(super) fn entry_symbol_color(entry: &BgDisplayEntry) -> (&'static str, Color) {
    if entry.is_error {
        (status_symbol::ERROR, Color::Red)
    } else if !entry.is_active {
        (status_symbol::DONE, Color::Green)
    } else if entry.current_tool.is_some() {
        (status_symbol::RUNNING, Color::White)
    } else {
        (status_symbol::IDLE, Color::Yellow)
    }
}

#[cfg(test)]
#[path = "bg_task_area_render_test.rs"]
mod tests;

/// 测试探针：把最近完成帧的区域与当前热区表交给挂载期访问者。
///
/// `State<T>` 没有公开构造 API，热区表只能从真实挂载中取得；区域是共享 cell，
/// 读到的正是事件期使用的那份绘制回填值。
#[cfg(test)]
pub(super) struct MountedBottomArea {
    pub(super) area: Rc<Cell<Option<Rect>>>,
    pub(super) hits: State<Arc<Vec<BgTaskLineHit>>>,
}

#[cfg(test)]
type ProbeVisitor = Box<dyn FnMut(MountedBottomArea)>;

#[cfg(test)]
thread_local! {
    static PROBE: std::cell::RefCell<Option<ProbeVisitor>> = const { std::cell::RefCell::new(None) };
}

/// 安装挂载期访问者（测试用；每次渲染帧回调一次）。
#[cfg(test)]
pub(super) fn install_probe(visitor: ProbeVisitor) {
    PROBE.with(|slot| *slot.borrow_mut() = Some(visitor));
}

/// 卸载访问者：断言 panic 也不把句柄泄漏给同线程的后续用例。
#[cfg(test)]
pub(super) fn clear_probe() {
    PROBE.with(|slot| *slot.borrow_mut() = None);
}

/// 每帧把区域与热区交给测试访问者（不消费）。
#[cfg(test)]
pub(super) fn visit_mounted_area(panel: MountedBottomArea) {
    PROBE.with(|slot| {
        if let Some(visitor) = slot.borrow_mut().as_mut() {
            visitor(panel);
        }
    });
}

use crate::kit::atoms::BgDisplayEntry;
