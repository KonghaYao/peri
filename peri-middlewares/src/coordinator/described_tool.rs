//! Tool wrapper that overrides only the model-visible description.
//!
//! Coordinator mode must change how `Agent` is described without replacing its
//! schema or execution path. Every other [`BaseTool`] method delegates verbatim.

use std::time::Duration;

use async_trait::async_trait;
use peri_agent::tools::{BaseTool, BoundToolInvocation, ContextRetention, ToolContext, ToolOutput};

/// 同 schema、不同描述的工具视图；`Arc` 让上游工具实例继续被原装配持有。
pub struct DescribedTool {
    inner: std::sync::Arc<dyn BaseTool>,
    description: String,
}

impl DescribedTool {
    #[must_use]
    pub fn new(inner: std::sync::Arc<dyn BaseTool>, description: impl Into<String>) -> Self {
        Self {
            inner,
            description: description.into(),
        }
    }
}

#[async_trait]
impl BaseTool for DescribedTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> serde_json::Value {
        self.inner.parameters()
    }

    async fn invoke(
        &self,
        input: serde_json::Value,
        ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        self.inner.invoke(input, ctx).await
    }

    async fn invoke_output(
        &self,
        input: serde_json::Value,
        ctx: ToolContext<'_>,
    ) -> Result<ToolOutput, Box<dyn std::error::Error + Send + Sync>> {
        self.inner.invoke_output(input, ctx).await
    }

    fn bind_invocation(
        &self,
        input: serde_json::Value,
    ) -> Result<Option<BoundToolInvocation>, Box<dyn std::error::Error + Send + Sync>> {
        self.inner.bind_invocation(input)
    }

    fn mcp_server_name(&self) -> Option<&str> {
        self.inner.mcp_server_name()
    }

    fn mcp_tool_name(&self) -> Option<&str> {
        self.inner.mcp_tool_name()
    }

    fn builtin_mcp_instance(&self) -> Option<&str> {
        self.inner.builtin_mcp_instance()
    }

    fn timeout(&self) -> Option<Duration> {
        self.inner.timeout()
    }

    fn aliases(&self) -> &[&str] {
        self.inner.aliases()
    }

    fn output_char_limit(&self) -> Option<usize> {
        self.inner.output_char_limit()
    }

    fn prefers_persist(&self) -> bool {
        self.inner.prefers_persist()
    }

    fn context_retention(&self) -> ContextRetention {
        self.inner.context_retention()
    }

    fn is_direct(&self) -> bool {
        self.inner.is_direct()
    }

    fn visible_to_model(&self) -> bool {
        self.inner.visible_to_model()
    }

    fn title(&self) -> Option<&str> {
        self.inner.title()
    }

    fn namespace(&self) -> Option<&str> {
        self.inner.namespace()
    }

    fn prompt_declaration(&self) -> Option<String> {
        self.inner.prompt_declaration()
    }
}
