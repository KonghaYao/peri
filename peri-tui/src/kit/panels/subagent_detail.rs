//! Live child transcripts share the main timeline. The panel owns its identity header,
//! navigation trail and the explicit paged child-history view.

#[path = "child_history_detail.rs"]
mod child_history;
#[path = "subagent_detail_cache.rs"]
mod render_cache;

#[cfg(test)]
#[path = "subagent_detail_test.rs"]
mod tests;

#[cfg(test)]
use crate::kit::message_area::grid::GridSpec;
#[cfg(test)]
use crate::kit::tui_render_unit::TuiRenderUnit;
#[cfg(test)]
use ratatui_kit::ratatui::layout::Rect;

mod navigation;
mod source;
pub(crate) use navigation::{clear_navigation, open_root};
mod sub_agent_detail_panel;
use self::sub_agent_detail_panel as detail_panel;
pub use detail_panel::*;

#[cfg(test)]
use crate::kit::atoms::BgDisplayEntry;
