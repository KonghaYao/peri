//! 工作区 Kanban 只读面板（goal → task → item）。

mod kanban_panel;
pub use kanban_panel::*;

#[cfg(test)]
#[path = "kanban/tests.rs"]
mod tests;
