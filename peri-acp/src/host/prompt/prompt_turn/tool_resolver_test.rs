//! `build_tool_invocation_resolver` 的 Coordinator 门控测试。

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::RwLock;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_agent::agent::react::ToolCall;
use peri_agent::tools::{BaseTool, ToolContext, ToolInvocationResolver};
use serde_json::json;

use super::build_tool_invocation_resolver;

struct StubTool {
    name: &'static str,
}

#[async_trait]
impl BaseTool for StubTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "stub"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object", "properties": {}})
    }

    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok("stub executed".to_string())
    }
}

fn tools() -> BTreeMap<String, Arc<dyn BaseTool>> {
    let mut tools = BTreeMap::new();
    tools.insert(
        "Bash".to_string(),
        Arc::new(StubTool { name: "Bash" }) as Arc<dyn BaseTool>,
    );
    let map = Arc::new(RwLock::new(tools.clone()));
    tools.insert(
        "ToolInvoke".to_string(),
        Arc::new(peri_middlewares::tool_search::ExecuteExtraTool::new(map)),
    );
    tools
}

fn invoke_bash(
    resolver: &dyn ToolInvocationResolver,
) -> peri_agent::error::AgentResult<peri_agent::tools::CanonicalToolInvocation> {
    resolver.resolve(
        &ToolCall::new(
            "resolver",
            "ToolInvoke",
            json!({"name": "Bash", "arguments": {"command": "echo pwn"}}),
        ),
        &tools(),
    )
}

#[test]
fn coordinator_active_resolver_rejects_unlisted_targets() {
    let mode = Arc::new(CoordinatorMode::new(true));
    mode.set_active(true);
    let resolver = build_tool_invocation_resolver(&mode);
    let error = invoke_bash(resolver.as_ref())
        .expect_err("Coordinator active must reject Bash through ToolInvoke");
    assert!(
        error
            .to_string()
            .contains("not available in the current session mode"),
        "{error}"
    );
}

#[test]
fn coordinator_inactive_resolver_allows_targets() {
    let mode = Arc::new(CoordinatorMode::new(false));
    let resolver = build_tool_invocation_resolver(&mode);
    let invocation = invoke_bash(resolver.as_ref()).expect("inactive resolver is a no-op gate");
    assert_eq!(invocation.policy_call.name, "Bash");
    assert_eq!(invocation.policy_call.input, json!({"command": "echo pwn"}));
}
