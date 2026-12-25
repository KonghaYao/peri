//! ratatui-kit 集成模块。
//!
//! 该模块包含所有 ratatui-kit `#[component]` 组件。
//! Phase 1-3：面板、弹窗、布局组件（编译桩）。
//! Phase 4：事件系统统一——atoms/acp_bridge/event_handlers/mention/slash。
//! Phase 5：Widget 桥接组件——message_area/input_area。

pub mod acp_bridge;
pub mod acp_events;
pub mod acp_notifier;
pub mod acp_types;
pub mod app_shell;
pub mod ask_user_action;
pub mod atoms;
pub(crate) mod auth_browser;
pub mod bg_task_area;
pub mod bg_task_click;
pub mod bg_task_identity;
pub mod bg_task_live;
pub(crate) mod bg_task_status;
pub(crate) mod child_run_routing;
pub(crate) mod clipboard;
pub(crate) mod config_service;
pub(crate) mod context_usage;
pub(crate) mod cron_format;
pub mod diff_parser;
pub(crate) mod display_retention;
pub mod entry;
pub(crate) mod entry_render_cache;
pub mod event_handlers;
pub mod exit_hint;
pub mod focus_router;
pub(crate) mod fold_overrides;
pub mod genui;
pub mod history_page_consumer;
pub mod history_paging;
pub mod history_v2;
pub mod history_window;
pub mod hitl_response;
pub mod image_overlay;
pub mod image_preview;
pub mod image_safety;
pub(crate) mod image_view;
pub(crate) mod image_viewer;
pub(crate) mod image_viewer_host;
pub(crate) mod inline_image;
pub mod inline_nav;
pub mod input_area;
pub mod input_history;
pub mod layout;
pub(crate) mod markdown;
pub(crate) mod memory_pressure;
pub mod mention_popup;
pub(crate) mod mermaid;
pub mod message_area;
pub mod mouse_router;
pub(crate) mod no_color;
pub mod open_url;
pub mod panel_overlay;
pub mod panel_registry;
pub mod panel_scroll;
pub mod panels;
pub mod panic;
pub(crate) mod permission_mode;
pub mod popup_overlay;
pub mod popups;
pub mod program_resume;
pub(crate) mod program_status;
pub(crate) mod quest;
pub(crate) mod retained_bytes;
pub mod rewind_action;
pub mod rewind_candidates;
pub(crate) mod scrollbar_chrome;
pub mod service_snapshot;
pub mod session_boundary;
pub mod setup_wizard;
pub(crate) mod shell_summary;
pub mod slash_completion;
pub mod slash_projection;
pub mod status_bar;
pub(crate) mod steer_command;
pub(crate) mod steer_consumer;
pub mod steer_queue;
pub(crate) mod steer_report;
pub(crate) mod steer_state;
pub mod stream_data;
pub(crate) mod subagent_preview;
pub(crate) mod submit_admission;
pub mod submit_consumer;
pub mod submit_request;
pub mod terminal_caps;
pub(crate) mod terminal_query;
pub mod text_selection;
pub mod text_util;
pub mod thread_load_consumer;
pub mod tool_display;
pub mod tool_semantics;
pub mod tui_render_unit;
pub mod ui_command;
pub mod welcome;
pub(crate) mod workspace_switch;

/// 服务端恢复准备失败且该会话不可执行时，`_peri/turn` 的确定性拒绝码。
pub(crate) const RECOVERY_EXECUTION_BLOCKED_CODE: i64 = -32017;
pub mod workflow_snapshot;

// Phase 3: 导出布局组件
pub use app_shell::AppShell;
pub use layout::SessionColumn;
pub use status_bar::StatusBar;

#[cfg(test)]
#[path = "markdown_profile_test.rs"]
mod markdown_profile_tests;

#[cfg(test)]
mod timeline_work_test;
