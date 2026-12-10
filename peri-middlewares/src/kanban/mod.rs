//! 工作区 Kanban：goal → task → item 三级任务板。
//!
//! 模块边界（设计 §5/§12）：
//! - [`types`]：领域模型、状态机、id 与共享错误；
//! - [`parser`]：严格 Markdown parser/writer；
//! - [`store`]：`<workspace>/.peri/kanban/` 原子读写；
//! - [`tool`]：direct `Kanban` 工具。
//!
//! Coordinator 模式、ACP 事件与 TUI 面板不在本模块内。

pub mod middleware;
pub mod parser;
pub mod store;
pub mod tool;
pub mod types;

pub use middleware::KanbanMiddleware;
pub use parser::{parse_goal, parse_goal_at, render_goal};
pub use store::KanbanStore;
pub use tool::KanbanTool;
pub use types::{
    Goal, GoalStatus, Item, ItemStatus, KanbanError, KanbanErrorKind, Priority, Task, TaskStatus,
};

#[cfg(test)]
#[path = "parser_test.rs"]
mod parser_test;
#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
#[cfg(test)]
#[path = "tool_test.rs"]
mod tool_test;
#[cfg(test)]
#[path = "types_test.rs"]
mod types_test;
