use super::{async_trait, hook_state, AgentResult, Arc, Middleware, RwLock};

/// AgentsMdMiddleware - 注入项目指引文件（AGENTS.md / CLAUDE.md）
///
/// 内容来自会话冻结的项目指令（Full Compact 刷新后的整份快照同样经
/// `frozen_contribution` 提供）；本类型不执行文件系统 I/O。
pub struct AgentsMdMiddleware {
    /// 无刷新快照时的贡献文本（构造时由冻结内容合成；只读使用）。
    pub(super) cached_contribution: Arc<RwLock<Option<String>>>,
}

impl std::fmt::Debug for AgentsMdMiddleware {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentsMdMiddleware")
            .finish_non_exhaustive()
    }
}

impl AgentsMdMiddleware {
    #[must_use]
    pub fn new() -> Self {
        Self {
            cached_contribution: Arc::new(RwLock::new(None)),
        }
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
        self.cached_contribution
            .read()
            .expect("frozen prompt contribution must not expose an interrupted cache update")
            .clone()
    }

    fn frozen_contribution(
        &self,
        snapshot: &peri_agent::session::exec::executor::FrozenSessionData,
    ) -> Option<String> {
        let parts: Vec<_> = [snapshot.claude_md(), snapshot.claude_local_md()]
            .into_iter()
            .flatten()
            .filter(|p| !p.trim().is_empty())
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    async fn before_agent(&self, _state: &mut dyn hook_state::BeforeAgentState) -> AgentResult<()> {
        // 内容由冻结快照或其提交后的整份刷新提供，不在普通 Reason 重读 workspace。
        Ok(())
    }
}
