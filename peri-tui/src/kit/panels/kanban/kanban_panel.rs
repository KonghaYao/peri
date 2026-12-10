//! Kanban 面板：只读展示会话工作区的三层任务板。
//!
//! 数据来自 `kanban/snapshot` 投影（`KANBAN_PANEL` atom）。本组件不写看板、不
//! 触发分派；`r` 只重发一次只读请求。

use crate::app::panel_types::PanelKind;
use crate::i18n;
use crate::kit::atoms::{
    ACP_CLIENT_HANDLE, ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, KANBAN_PANEL, LANG_VERSION,
};
use crate::kit::kanban_snapshot::{KanbanPanelState, ensure_poller, refresh_now, set_panel_state};
use fluent_bundle::FluentValue;
use peri_acp_types::kanban::KanbanGoal;
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::panel_mouse::AreaTracker;
use ratatui_kit::crossterm::event::Event;
use ratatui_kit::crossterm::event::KeyCode;
use ratatui_kit::crossterm::event::KeyEventKind;
use ratatui_kit::crossterm::event::KeyModifiers;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::style::Stylize;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use ratatui_kit::ratatui::widgets::Paragraph;

/// 行类型只决定颜色；文本构建是纯函数，渲染测试不依赖主题。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KanbanLineKind {
    Goal,
    Task,
    Item,
    Meta,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct KanbanLine {
    pub kind: KanbanLineKind,
    pub text: String,
}

#[component]
pub fn KanbanPanel(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let _lang = hooks.use_atom(&LANG_VERSION);
    let state_store = hooks.use_atom(&KANBAN_PANEL);
    let state = state_store.read().clone();
    let _ = state_store;
    let _ = hooks.use_atom(&ACTIVE_SESSION_ID);
    let _ = hooks.use_atom(&BRIDGE_RESET_COUNTER);

    // 面板每次挂载都会重开一次投影：旧会话的棋盘不能继续显示。轮询单例由
    // kanban_snapshot 保证不重复；关闭后由 tick 自行退出。
    hooks.use_effect(
        move || {
            set_panel_state(KanbanPanelState::Loading);
            match ACP_CLIENT_HANDLE.get().cloned() {
                Some(client) => ensure_poller(client),
                None => set_panel_state(KanbanPanelState::Error {
                    message: i18n::tr("panel-kanban-no-client"),
                    path: None,
                }),
            }
        },
        (),
    );

    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::Normal,
        EventOptions { hit_test: true },
        move |event| {
            if let Event::Key(key) = &event
                && key.kind == KeyEventKind::Press
                && key.code == KeyCode::Char('r')
                && !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
            {
                refresh_now();
                return EventResult::Consumed;
            }
            EventResult::Ignored
        },
    );

    let sv = hooks.use_state(ScrollViewState::default);
    let area = hooks.use_hook(AreaTracker::new).rect;

    let lines = render_lines(&state);
    let theme = theme_def.read();
    let content: Vec<Line<'static>> = lines
        .into_iter()
        .map(|line| {
            let style = match line.kind {
                KanbanLineKind::Goal => Style::new()
                    .fg(theme.component.panel.title)
                    .add_modifier(ratatui::style::Modifier::BOLD),
                KanbanLineKind::Task | KanbanLineKind::Item => {
                    Style::new().fg(theme.semantic.text.primary)
                }
                KanbanLineKind::Meta => Style::new().fg(theme.semantic.text.muted),
                KanbanLineKind::Warning => Style::new().fg(theme.semantic.status.warning),
            };
            Line::from(Span::styled(line.text, style))
        })
        .collect();
    drop(theme);
    let content = if content.is_empty() {
        Paragraph::new(Line::from(i18n::tr("common-empty")))
    } else {
        Paragraph::new(ratatui::text::Text::from(content))
    };

    crate::kit::panel_scroll::register_panel_scroll(
        PanelKind::Kanban,
        area.unwrap_or_default(),
        sv,
    );

    panel_shell!(PanelKind::Kanban, {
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

/// 纯文本投影：加载 / 空 / 错 / 禁用与完整三层树共用同一入口。
pub(super) fn render_lines(state: &KanbanPanelState) -> Vec<KanbanLine> {
    let mut lines = Vec::new();
    match state {
        KanbanPanelState::Loading => {
            lines.push(meta(i18n::tr("panel-kanban-loading")));
        }
        KanbanPanelState::Disabled => {
            lines.push(warning(i18n::tr("panel-kanban-disabled")));
            lines.push(meta(i18n::tr("panel-kanban-disabled-hint")));
        }
        KanbanPanelState::Error { message, path } => {
            lines.push(warning(i18n::tr_args(
                "panel-kanban-error",
                &[("message".to_string(), FluentValue::from(message.clone()))],
            )));
            if let Some(path) = path {
                lines.push(meta(i18n::tr_args(
                    "panel-kanban-error-path",
                    &[("path".to_string(), FluentValue::from(path.clone()))],
                )));
            }
            lines.push(meta(i18n::tr("panel-kanban-retry-hint")));
        }
        KanbanPanelState::Ready(snapshot) => {
            if snapshot.goals.is_empty() {
                lines.push(meta(i18n::tr("panel-kanban-empty")));
                lines.push(meta(i18n::tr("panel-kanban-empty-hint")));
            } else {
                for goal in &snapshot.goals {
                    push_goal(&mut lines, goal);
                }
            }
            lines.push(meta(i18n::tr("panel-kanban-refresh-hint")));
        }
    }
    lines
}

fn push_goal(lines: &mut Vec<KanbanLine>, goal: &KanbanGoal) {
    lines.push(KanbanLine {
        kind: KanbanLineKind::Goal,
        text: i18n::tr_args(
            "panel-kanban-goal-header",
            &[
                ("title".to_string(), FluentValue::from(goal.title.clone())),
                ("status".to_string(), FluentValue::from(goal.status.clone())),
                (
                    "priority".to_string(),
                    FluentValue::from(goal.priority.clone()),
                ),
                (
                    "updated".to_string(),
                    FluentValue::from(goal.updated.clone()),
                ),
            ],
        ),
    });
    for task in &goal.tasks {
        lines.push(KanbanLine {
            kind: KanbanLineKind::Task,
            text: format!(
                "  {}",
                i18n::tr_args(
                    "panel-kanban-task-header",
                    &[
                        ("title".to_string(), FluentValue::from(task.title.clone())),
                        ("status".to_string(), FluentValue::from(task.status.clone())),
                        (
                            "priority".to_string(),
                            FluentValue::from(task.priority.clone()),
                        ),
                    ],
                )
            ),
        });
        let assignee = task.assignee.clone().unwrap_or_else(|| "-".to_string());
        let depends = join_or_dash(&task.depends_on);
        lines.push(meta(format!(
            "      {}",
            i18n::tr_args(
                "panel-kanban-task-meta",
                &[
                    ("id".to_string(), FluentValue::from(task.id.clone())),
                    ("assignee".to_string(), FluentValue::from(assignee)),
                    ("depends".to_string(), FluentValue::from(depends)),
                    (
                        "attempts".to_string(),
                        FluentValue::from(i64::from(task.attempts)),
                    ),
                ],
            )
        )));
        if !task.blocked_by.is_empty() {
            lines.push(warning(format!(
                "      {}",
                i18n::tr_args(
                    "panel-kanban-task-blocked",
                    &[(
                        "blocked".to_string(),
                        FluentValue::from(join_or_dash(&task.blocked_by)),
                    )],
                )
            )));
        }
        if task.stale_dispatch {
            lines.push(warning(format!(
                "      {}",
                i18n::tr("panel-kanban-task-stale")
            )));
        }
        for item in &task.items {
            lines.push(KanbanLine {
                kind: KanbanLineKind::Item,
                text: format!(
                    "      {}",
                    i18n::tr_args(
                        "panel-kanban-item",
                        &[
                            (
                                "mark".to_string(),
                                FluentValue::from(item_mark(&item.status)),
                            ),
                            ("text".to_string(), FluentValue::from(item.text.clone())),
                        ],
                    )
                ),
            });
        }
    }
}

fn item_mark(status: &str) -> String {
    match status {
        "done" => "[x]".to_string(),
        "in_progress" => "[~]".to_string(),
        "skipped" => "[-]".to_string(),
        _ => "[ ]".to_string(),
    }
}

fn join_or_dash(values: &[String]) -> String {
    if values.is_empty() {
        "-".to_string()
    } else {
        values.join(", ")
    }
}

fn meta(text: String) -> KanbanLine {
    KanbanLine {
        kind: KanbanLineKind::Meta,
        text,
    }
}

fn warning(text: String) -> KanbanLine {
    KanbanLine {
        kind: KanbanLineKind::Warning,
        text,
    }
}
