//! 工作区 Kanban：task → item 双层任务板。
//!
//! 模块边界（设计 §5/§12）：
//! - [`types`]：领域模型、状态机、id 与共享错误；
//! - [`parser`]：严格 Markdown parser/writer；
//! - [`store`]：`<workspace>/.peri/kanban/` 原子读写；
//! - [`tool`]：direct `Kanban` 工具；
//! - [`server`]：MCP 工具面与 `kanban://` 快照资源。
//!
//! Coordinator 模式、ACP 事件与 TUI 面板不在本 crate 内。宿主路由由 v5
//! `kanban` 能力经 `peri-middlewares` 的 dispatch/router 接入；本 crate 不依赖
//! `peri-middlewares`，能力关闭与继承策略由宿主层执行。

pub mod parser;
pub mod server;
pub mod snapshot;
pub mod store;
pub mod tool;
pub mod types;

pub use parser::{parse_task, parse_task_at, render_task};
pub use server::KanbanMcpServer;
pub use store::KanbanStore;
pub use tool::KanbanTool;
pub use types::{Item, ItemStatus, KanbanError, KanbanErrorKind, Priority, Task, TaskStatus};

#[cfg(test)]
#[path = "parser_test.rs"]
mod parser_test;
#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
#[cfg(test)]
#[path = "types_test.rs"]
mod types_test;

#[cfg(test)]
#[path = "tool_attempt_test.rs"]
mod tool_attempt_test;
#[cfg(test)]
#[path = "tool_invocation_test.rs"]
mod tool_invocation_test;
#[cfg(test)]
#[path = "tool_query_test.rs"]
mod tool_query_test;
#[cfg(test)]
#[path = "tool_test.rs"]
mod tool_test;
#[cfg(test)]
#[path = "tool_test_support.rs"]
mod tool_test_support;

#[cfg(test)]
#[path = "resources_test.rs"]
mod resources_test;
#[cfg(test)]
#[path = "server_test.rs"]
mod server_test;
#[cfg(test)]
#[path = "server_test_support.rs"]
mod server_test_support;
#[cfg(test)]
#[path = "server_wire_test.rs"]
mod server_wire_test;
