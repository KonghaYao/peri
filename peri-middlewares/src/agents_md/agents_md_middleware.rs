use super::{async_trait, hook_state, AgentResult, Arc, Middleware, RwLock};

/// AgentsMdMiddleware - 注入项目指引文件（AGENTS.md / CLAUDE.md）
///
/// 内容默认来自会话冻结的项目指令；可选的 Full Compact 运行态替换由宿主资源端口提供。本类型不执行文件系统 I/O。
pub struct AgentsMdMiddleware {
    /// 贡献文本（构造时由冻结内容合成；只读使用）。
    pub(super) cached_contribution: Arc<RwLock<Option<String>>>,
    live: Option<(String, Arc<dyn peri_acp_types::ports::McpPoolPort>)>,
}

impl std::fmt::Debug for AgentsMdMiddleware {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentsMdMiddleware")
            .field("live_refresh", &self.live.is_some())
            .finish_non_exhaustive()
    }
}

impl AgentsMdMiddleware {
    #[must_use]
    pub fn new() -> Self {
        Self {
            cached_contribution: Arc::new(RwLock::new(None)),
            live: None,
        }
    }

    #[must_use]
    pub fn with_live_refresh(
        mut self,
        session_id: String,
        pool: Arc<dyn peri_acp_types::ports::McpPoolPort>,
    ) -> Self {
        self.live = Some((session_id, pool));
        self
    }

    /// 注入冻结的指令正文（main 已含 `@import` 展开；local 为 `CLAUDE.local.md`）。
    ///
    /// M4：main 与 local 是**独立输入**，任一非空都应贡献——`None`（该来源
    /// 不可得）与 `Some("")`（显式空快照）语义不同但都不贡献，且**不授权重新
    /// 扫描**（本中间件无任何文件系统回落）。合成口径：非空白部分按
    /// main → local 顺序以空行连接；全为空白时整体不贡献。
    #[must_use]
    pub fn with_frozen_parts(self, main: Option<String>, local: Option<String>) -> Self {
        let mut parts: Vec<String> = Vec::new();
        {
            let frozen_parts = [main, local].into_iter().flatten();
            for part in frozen_parts {
                if !part.trim().is_empty() {
                    parts.push(part);
                }
            }
        }
        if !parts.is_empty() {
            *self
                .cached_contribution
                .write()
                .expect("frozen prompt contribution must not expose an interrupted cache update") =
                Some(parts.join("\n\n"));
        }
        self
    }
}

impl Default for AgentsMdMiddleware {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Middleware for AgentsMdMiddleware {
    fn name(&self) -> &str {
        peri_acp_types::meta_harness::ChainSlot::AgentsMd.name()
    }

    fn prompt_contribution(&self) -> Option<String> {
        if let Some(snapshot) = self
            .live
            .as_ref()
            .and_then(|(id, pool)| pool.refreshed_project_instructions(id))
        {
            let parts: Vec<&str> = [snapshot.main.as_deref(), snapshot.local.as_deref()]
                .into_iter()
                .flatten()
                .filter(|part| !part.trim().is_empty())
                .collect();
            return (!parts.is_empty()).then(|| parts.join("\n\n"));
        }
        self.cached_contribution
            .read()
            .expect("frozen prompt contribution must not expose an interrupted cache update")
            .clone()
    }

    async fn after_applied_full_compact(&self, cancel: &tokio_util::sync::CancellationToken) {
        if let Some((session_id, pool)) = &self.live {
            if let Err(error) = pool.refresh_project_instructions(session_id, cancel).await {
                tracing::warn!(%error, "full compact kept the previous project instructions");
            }
        }
    }

    async fn before_agent(&self, _state: &mut dyn hook_state::BeforeAgentState) -> AgentResult<()> {
        // 普通 Reason 不读 workspace。读取仅由已提交的 Full Compact 触发。
        Ok(())
    }
}
