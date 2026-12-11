//! 面板组件集合 —— ratatui-kit `#[component]` 版本。
macro_rules! panel_shell {
    ($kind:expr, { $($children:tt)* }) => {{
        ratatui_kit::element!(
            Border(
                flex_direction: ratatui_kit::ratatui::layout::Direction::Vertical,
                border_style: ratatui_kit::ratatui::style::Style::new()
                    .fg(peri_theme::atoms::THEME_ATOM.state().read().component.panel.border),
                borders: ratatui_kit::ratatui::widgets::Borders::TOP
                    | ratatui_kit::ratatui::widgets::Borders::BOTTOM,
                top_title: ratatui_kit::ratatui::text::Line::from(
                    crate::kit::panel_registry::panel_title($kind),
                )
                .fg(peri_theme::atoms::THEME_ATOM.state().read().component.panel.title)
                .bold()
                .centered(),
                bottom_title: ratatui_kit::ratatui::text::Line::from(
                    crate::kit::panel_registry::panel_config_source($kind),
                ),
                width: ratatui_kit::ratatui::layout::Constraint::Fill(1),
            ) {
                $($children)*
            }
        )
    }};
}

pub mod agent;
pub mod ask_user;
pub mod config;
pub mod cron;
pub mod goal;
pub mod history_detail;
pub mod hooks;
pub mod kanban;
pub mod login;
pub mod mcp;
pub mod memory;
pub mod mermaid_diagram;
pub mod model;
pub mod plugin;
pub(crate) mod shared;
pub mod shell_detail;
pub mod status;
pub mod subagent_detail;
pub mod tasks;
pub mod theme;
pub mod thread_browser;
pub mod workflow;
