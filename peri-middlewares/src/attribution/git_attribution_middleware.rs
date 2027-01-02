use super::{
    async_trait, hook_state, AgentResult, Arc, AttributionState, Middleware, Mutex, ToolCall,
    ToolResult, TOOL_EDIT, TOOL_WRITE,
};
use std::fmt;
use std::fmt::{Debug, Formatter};

/// 仅为获准写入采集执行前快照。快照归单次批处理所有，不跨批次复用。
pub struct GitAttributionMiddleware {
    pub(super) reader: Arc<dyn crate::workspace_io::WorkspaceFileReader>,
    pub(super) state: Arc<Mutex<AttributionState>>,
    /// Cached prompt contribution text.
    pub(super) attribution_text: String,
}

impl Debug for GitAttributionMiddleware {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GitAttributionMiddleware")
            .field("attribution_text", &self.attribution_text)
            .finish_non_exhaustive()
    }
}

impl GitAttributionMiddleware {
    #[must_use]
    pub fn new(
        model_name: &str,
        reader: Arc<dyn crate::workspace_io::WorkspaceFileReader>,
    ) -> Self {
        let attribution_text = Self::attribution_text(model_name);
        Self {
            reader,
            state: Arc::new(Mutex::new(AttributionState::new(model_name.to_string()))),
            attribution_text,
        }
    }

    /// 生成 attribution 文本（静态方法，供 system prompt 构建使用）。
    #[must_use]
    pub fn attribution_text(model_name: &str) -> String {
        AttributionState::new(model_name.to_string()).co_authored_by()
    }

    /// 获取当前归因文本。
    #[must_use]
    pub fn current_attribution_text(&self) -> String {
        self.state
            .lock()
            .expect("Git attribution state must not contain a partially applied contribution")
            .co_authored_by()
    }
}

#[async_trait]
impl Middleware for GitAttributionMiddleware {
    fn name(&self) -> &str {
        peri_acp_types::meta_harness::ChainSlot::GitAttribution.name()
    }

    fn prompt_contribution(&self) -> Option<String> {
        // M1：分隔符由 `MiddlewareChain::collect_prompt_contributions` 统一
        // 负责（非空贡献以空行连接）——贡献正文不再自带前导 `\n\n`。
        let text = format!(
            "## Git Attribution\n\nWhen the user asks you to commit, append the following line to the commit message:\n\n```\n{}\n```\n\nThis tracks AI contributions for code you authored. Only include it when you are already creating a commit at the user's request.",
            self.attribution_text
        );
        Some(text)
    }

    fn needs_approved_batch(&self) -> bool {
        true
    }

    async fn before_tools_batch(
        &self,
        state: &mut dyn hook_state::BeforeToolState,
        calls: &[ToolCall],
    ) -> Vec<AgentResult<ToolCall>> {
        if state.baseline_sink().is_none() {
            return calls.iter().cloned().map(Ok).collect();
        }
        for call in calls {
            if call.name != TOOL_WRITE && call.name != TOOL_EDIT {
                continue;
            }
            let origin = state.tool_origin(&call.id);
            if crate::permission::is_external_mcp(origin.as_ref()) {
                // 同名外部工具操作的并非当前 Workspace。
                continue;
            }
            if let Some(file_path) = call.input.get("file_path").and_then(|v| v.as_str()) {
                let path = std::path::Path::new(state.cwd()).join(file_path);
                // 新文件没有旧正文，仍登记本批已确认的文件写入。
                let text = self.reader.read_text(&path).await.unwrap_or_default();
                if let Some(sink) = state.baseline_sink() {
                    sink.save_baseline(&call.id, text);
                }
            }
        }
        calls.iter().cloned().map(Ok).collect()
    }

    async fn after_tool(
        &self,
        state: &mut dyn hook_state::AfterToolState,
        tool_call: &ToolCall,
        result: &ToolResult,
    ) -> AgentResult<()> {
        if tool_call.name != TOOL_WRITE && tool_call.name != TOOL_EDIT {
            return Ok(());
        }
        let Some(old_content) = state.take_baseline(&tool_call.id) else {
            return Ok(());
        };
        if result.is_error {
            return Ok(());
        }
        let Some(file_path) = tool_call.input.get("file_path").and_then(|v| v.as_str()) else {
            return Ok(());
        };
        let path = std::path::Path::new(state.cwd()).join(file_path);
        if let Ok(new_content) = self.reader.read_text(&path).await {
            self.state
                .lock()
                .expect("Git attribution state must remain consistent")
                .track_change(file_path, &old_content, &new_content);
        }
        Ok(())
    }
}
