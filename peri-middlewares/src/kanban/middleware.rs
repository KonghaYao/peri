//! `KanbanMiddleware`：为主链提供 direct `Kanban` 工具。
//!
//! 看板状态归 [`KanbanTool`]；本中间件只做链槽位装配，不读文件、不改状态。
//! 工具根目录来自宿主解析的 workspace root，而不是会话 cwd（子目录会话共享
//! 同一块看板）。

use std::path::PathBuf;

use async_trait::async_trait;
use peri_agent::middleware::Middleware;
use peri_agent::tools::BaseTool;

use super::tool::KanbanTool;

/// 链槽位持有者；`collect_tools` 固定使用装配时注入的 workspace root。
pub struct KanbanMiddleware {
    root: PathBuf,
}

impl KanbanMiddleware {
    #[must_use]
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            root: workspace_root.into(),
        }
    }

    #[must_use]
    pub fn workspace_root(&self) -> &std::path::Path {
        &self.root
    }
}

#[async_trait]
impl Middleware for KanbanMiddleware {
    fn name(&self) -> &str {
        peri_acp_types::meta_harness::ChainSlot::Kanban.name()
    }

    fn collect_tools(&self, _cwd: &str) -> Vec<Box<dyn BaseTool>> {
        vec![Box::new(KanbanTool::new(&self.root))]
    }
}
