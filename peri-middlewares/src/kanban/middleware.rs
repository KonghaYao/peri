//! `KanbanMiddleware`：为主链提供 direct `Kanban` 工具。
//!
//! 看板状态归 [`KanbanTool`]；本中间件只做链槽位装配，不读文件、不改状态。

use async_trait::async_trait;
use peri_agent::middleware::Middleware;
use peri_agent::tools::BaseTool;

use super::tool::KanbanTool;

/// 链槽位持有者；`collect_tools` 按会话 cwd 构造工具，工作区由宿主解析。
pub struct KanbanMiddleware;

impl KanbanMiddleware {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Default for KanbanMiddleware {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Middleware for KanbanMiddleware {
    fn name(&self) -> &str {
        peri_acp_types::meta_harness::ChainSlot::Kanban.name()
    }

    fn collect_tools(&self, cwd: &str) -> Vec<Box<dyn BaseTool>> {
        vec![Box::new(KanbanTool::new(cwd))]
    }
}
