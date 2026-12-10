//! ratatui-kit StatusPanel component.
//!
//! S6c：双 Tab（Service / Context）——Service Tab 直接从 `SERVICE_SNAPSHOT` atom
//! 读 CPU/MEM/provider/model/permission_mode/cron 统计，**无需任何 mock**。
//! Context Tab 暂显示占位（context token 计数需要 S11 解耦后从 ACP 流接入）。
//!
//! hook 顺序（TUI-HOOK-001）：`hooks.use_*` 无条件排在函数体前部，条件分支与提前
//! `return` 一律排在其后——某条分支少调一个 hook，框架就会按下标取到错位的 hook
//! 而 panic（ratatui-kit `Hooks::use_hook`）。

use ratatui_kit::crossterm::event::Event;
use ratatui_kit::crossterm::event::KeyCode;
use ratatui_kit::crossterm::event::KeyEventKind;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::style::Stylize;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use ratatui_kit::ratatui::widgets::Paragraph;

use crate::app::panel_types::PanelKind;
use crate::i18n;

use crate::kit::memory_pressure::{MemoryPressure, memory_pressure};
use crate::kit::tui_render_unit::TuiRenderUnit;
use peri_theme::atoms::THEME_ATOM;

const TAB_SERVICE: usize = 0;
const TAB_CONTEXT: usize = 1;

#[component]
pub fn StatusPanel(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let active_tab = hooks.use_state(|| TAB_SERVICE);

    // S6c: 订阅 SERVICE_SNAPSHOT——后台 service_snapshot 2s 派生一次
    let snapshot_store = hooks.use_atom(&SERVICE_SNAPSHOT);
    let snap = snapshot_store.read().clone();
    let _ = snapshot_store; // StoreState 是 Copy，无需显式 drop

    // H1a: 订阅 VIEW_MODELS，从派生 Context Tab 的消息计数（committed + current_turn
    // 的 TuiRenderUnit 分类统计）。这避免了占位文本，让 Context Tab 反映真实状态。
    let vm_store = hooks.use_atom(&VIEW_MODELS);
    let vm_stats = derive_vm_stats(&vm_store.read());
    let _ = vm_store;

    // Cron 段订阅同一份读取阶段：只有成功的计划快照才报数字；加载/不可用/读取
    // 失败分别呈现，`0` 不能被「没读到」借用。
    let cron_projection_store = hooks.use_atom(&crate::kit::atoms::CRON_PROJECTION);
    let cron_projection = cron_projection_store.read().clone();
    let _ = cron_projection_store;
    let active_session = hooks.use_atom(&crate::kit::atoms::ACTIVE_SESSION_ID);
    let session_id = active_session.read().clone();
    let _ = active_session;
    let reset = hooks.use_atom(&crate::kit::atoms::BRIDGE_RESET_COUNTER);
    let bridge_reset = *reset.read();
    let _ = reset;
    let (cron_label, cron_state) =
        cron_snapshot_label(&snap, &cron_projection, &session_id, bridge_reset);

    let _lang_ver = hooks.use_atom(&LANG_VERSION);

    hooks.use_event_handler(EventScope::Current, EventPriority::Normal, move |event| {
        handle_status_event(event, active_tab)
    });

    #[cfg(test)]
    tests::visit_mounted_panel(tests::MountedPanel { active_tab });

    let tab = *active_tab.read();

    // ── Tab bar ──────────────────────────────────────────────────────
    // 激活 tab 是填充块：底色取 selection 表面（与消息区「当前项」同源）。
    // `component.panel.title` 是前景 token，dark / dracula 下等于 `text.primary`，
    // 用作底色会白底白字。
    let active_tab_style = Style::new()
        .fg(theme_def.read().semantic.text.primary)
        .bg(theme_def.read().semantic.surface.selection)
        .bold();
    let inactive_tab_style = Style::new().fg(theme_def.read().semantic.text.muted);
    let tab_bar = Paragraph::new(Line::from(vec![
        Span::styled(
            i18n::tr("status-tab-service"),
            if tab == TAB_SERVICE {
                active_tab_style
            } else {
                inactive_tab_style
            },
        ),
        Span::styled(
            i18n::tr("status-tab-context"),
            if tab == TAB_CONTEXT {
                active_tab_style
            } else {
                inactive_tab_style
            },
        ),
    ]));

    // ── Content ──────────────────────────────────────────────────────
    let provider_label = if snap.provider_name.is_empty() {
        i18n::tr("app-not-configured")
    } else {
        snap.provider_name.clone()
    };
    let model_label = if snap.model_alias.is_empty() {
        i18n::tr("app-empty")
    } else {
        snap.model_alias.clone()
    };
    let mode_label = if snap.permission_mode.is_empty() {
        "default".to_string()
    } else {
        snap.permission_mode.clone()
    };
    let mcp_label = format!("{}/{} connected", snap.mcp.connected, snap.mcp.total);
    let mcp_phase = match snap.mcp.init_phase {
        crate::kit::atoms::McpInitPhase::Pending => "pending",
        crate::kit::atoms::McpInitPhase::Initializing => "initializing",
        crate::kit::atoms::McpInitPhase::Ready => "ready",
        crate::kit::atoms::McpInitPhase::Failed => "failed",
    };

    // MEM 阈值色：正常态沿用 primary，超阈值取 warning / error；阈值唯一权威
    // 在 kit::memory_pressure（与 composer footer 共用）。
    let memory_style = Style::new().fg(match memory_pressure(snap.memory_mb) {
        MemoryPressure::Normal => theme_def.read().semantic.text.primary,
        MemoryPressure::Warning => theme_def.read().semantic.status.warning,
        MemoryPressure::Critical => theme_def.read().semantic.status.error,
    });

    let content_lines: Vec<Line<'_>> = match tab {
        TAB_SERVICE => vec![
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-provider"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    provider_label,
                    Style::new()
                        .fg(theme_def.read().semantic.text.primary)
                        .bold(),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-model"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    model_label,
                    Style::new()
                        .fg(theme_def.read().semantic.text.primary)
                        .bold(),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-permission"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    mode_label,
                    Style::new()
                        .fg(theme_def.read().semantic.border.active)
                        .bold(),
                ),
            ]),
            Line::from(""),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-cpu"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    format!("{:.1}%", snap.cpu_percent),
                    Style::new().fg(theme_def.read().semantic.text.primary),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-memory"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(format!("{} MB", snap.memory_mb), memory_style),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-mcp"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    mcp_label,
                    Style::new().fg(theme_def.read().semantic.status.success),
                ),
                Span::styled(
                    format!("  [{}]", mcp_phase),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-cron"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    cron_label,
                    Style::new().fg(match cron_state {
                        CronLabelState::Known => theme_def.read().semantic.text.primary,
                        CronLabelState::Stale => theme_def.read().semantic.status.warning,
                        CronLabelState::Unknown => theme_def.read().semantic.text.muted,
                    }),
                ),
            ]),
            Line::from(""),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-cwd"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    snap.cwd.clone(),
                    Style::new().fg(theme_def.read().semantic.text.primary),
                ),
            ]),
        ],
        TAB_CONTEXT => vec![
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-total-vms"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    format!("{}", vm_stats.total),
                    Style::new()
                        .fg(theme_def.read().semantic.text.primary)
                        .bold(),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-user-turns"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    format!("{}", vm_stats.user_bubbles),
                    Style::new().fg(theme_def.read().semantic.text.primary),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-assistant-turns"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    format!("{}", vm_stats.assistant_bubbles),
                    Style::new().fg(theme_def.read().semantic.text.primary),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-tool-calls"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    format!("{}", vm_stats.tool_cards),
                    Style::new().fg(theme_def.read().semantic.text.primary),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-subagent-groups"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    format!("{}", vm_stats.subagent_groups),
                    Style::new().fg(theme_def.read().semantic.text.primary),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    i18n::tr("status-label-system-notes"),
                    Style::new().fg(theme_def.read().semantic.text.muted),
                ),
                Span::styled(
                    format!("{}", vm_stats.system_notes),
                    Style::new().fg(theme_def.read().semantic.text.primary),
                ),
            ]),
            Line::from(""),
            Line::from(vec![Span::styled(
                "  Token-level budget requires ACP stream; VM counts shown here are derived locally.",
                Style::new().fg(theme_def.read().semantic.text.dim).italic(),
            )]),
        ],
        _ => vec![Line::from("  Unknown tab").fg(theme_def.read().semantic.text.muted)],
    };

    // ── Footer ───────────────────────────────────────────────────────
    let footer =
        Line::from(i18n::tr("panel-status-nav-hint")).fg(theme_def.read().semantic.text.dim);

    let content = Paragraph::new(ratatui::text::Text::from({
        let mut all: Vec<Line> = Vec::new();
        all.push(Line::from("")); // spacer after tab bar
        all.extend(content_lines);
        all.push(Line::from(""));
        all.push(footer);
        all
    }));

    panel_shell!(PanelKind::Status, {
            Text(text: tab_bar)
            Text(text: content)
    })
}

/// Cron 计数的可信度：只有成功快照（含标记过期的只读值）能给出数字。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CronLabelState {
    Known,
    Stale,
    Unknown,
}

/// Service 页签的 Cron 计数行。
///
/// 数字只来自成功的计划快照；加载、不可用与读取失败分别显示状态而不是 `0`。
/// 来源不连续（不是当前会话实例）时不报上一实例的数字。
fn cron_snapshot_label(
    snap: &crate::kit::atoms::ServiceSnapshot,
    projection: &crate::kit::atoms::CronProjection,
    session_id: &str,
    bridge_reset: u64,
) -> (String, CronLabelState) {
    use crate::kit::atoms::CronProjectionPhase as Phase;

    let counts = || format!("{} ({} enabled)", snap.cron_total, snap.cron_enabled);
    if !projection.is_same_scope(session_id, bridge_reset) {
        return (i18n::tr("status-cron-unavailable"), CronLabelState::Unknown);
    }
    match projection.phase {
        Phase::Ready => (counts(), CronLabelState::Known),
        Phase::Stale => (
            format!("{} · {}", counts(), i18n::tr("bg-task-cron-stale-mark")),
            CronLabelState::Stale,
        ),
        Phase::Loading => (i18n::tr("status-cron-loading"), CronLabelState::Unknown),
        Phase::Unavailable => (i18n::tr("status-cron-unavailable"), CronLabelState::Unknown),
        Phase::Failed => (i18n::tr("status-cron-failed"), CronLabelState::Unknown),
    }
}

/// H1a：从 ViewModelsSnapshot 派生按 TuiRenderUnit 类型分类的统计。
struct VmStats {
    total: usize,
    user_bubbles: usize,
    assistant_bubbles: usize,
    tool_cards: usize,
    subagent_groups: usize,
    system_notes: usize,
}

fn derive_vm_stats(snap: &crate::kit::atoms::ViewModelsSnapshot) -> VmStats {
    let mut s = VmStats {
        total: 0,
        user_bubbles: 0,
        assistant_bubbles: 0,
        tool_cards: 0,
        subagent_groups: 0,
        system_notes: 0,
    };
    for vm in snap.items.iter() {
        count_vm(vm, &mut s);
    }
    s.total =
        s.user_bubbles + s.assistant_bubbles + s.tool_cards + s.subagent_groups + s.system_notes;
    s
}

fn count_vm(vm: &TuiRenderUnit, s: &mut VmStats) {
    match vm {
        TuiRenderUnit::TuiUserBubble(_) => s.user_bubbles += 1,
        TuiRenderUnit::TuiAssistantBubble(_) => s.assistant_bubbles += 1,
        TuiRenderUnit::TuiToolCard(_) => s.tool_cards += 1,
        TuiRenderUnit::TuiSubAgentGroup(g) => {
            s.subagent_groups += 1;
            for child in g.view_models.iter() {
                count_vm(child, s);
            }
        }
        TuiRenderUnit::TuiSystemNote(_) => s.system_notes += 1,
        TuiRenderUnit::TuiCollapsedGroup(g) => {
            for child in g.view_models.iter() {
                count_vm(child, s);
            }
        }
        _ => {}
    }
}

fn close_panel() {
    // I19-A: 弹栈而非清空整个栈，避免同时打开多个不同组面板时关闭一个会全部关闭
    crate::kit::panel_registry::close_active_panel();
}

/// 面板事件处理——判定集中在这里，组件只做注册；测试经挂载探针取得句柄后直接投喂事件。
fn handle_status_event(event: Event, active_tab: State<usize>) -> EventResult {
    let Event::Key(key) = event else {
        return EventResult::Ignored;
    };
    if key.kind != KeyEventKind::Press {
        return EventResult::Ignored;
    }
    match key.code {
        KeyCode::Esc => close_panel(),
        KeyCode::Left => {
            *active_tab.write() = TAB_SERVICE;
        }
        KeyCode::Right => {
            *active_tab.write() = TAB_CONTEXT;
        }
        // Esc 由 PanelOverlay 上层处理
        _ => {}
    }
    EventResult::Consumed
}

#[cfg(test)]
#[path = "status_test.rs"]
mod tests;

use crate::kit::atoms::LANG_VERSION;

use crate::kit::atoms::SERVICE_SNAPSHOT;

use crate::kit::atoms::VIEW_MODELS;
