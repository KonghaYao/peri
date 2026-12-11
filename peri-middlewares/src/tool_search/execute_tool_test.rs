//! Tests for execute_tool

use super::{
    async_trait, json, Arc, BTreeMap, BaseTool, ExecuteExtraTool, ExecuteExtraToolResolver, RwLock,
    ToolCall, ToolInvocationResolver, Value, EXECUTE_EXTRA_TOOL_NAME, TOOL_INVOKE_NAME,
};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::tool_search::tool_index::ToolSearchIndex;

struct MockTool {
    name_str: String,
    desc_str: String,
    should_fail: bool,
    direct: bool,
    model_visible: bool,
    calls: Arc<AtomicUsize>,
    mcp_source: Option<&'static str>,
    mcp_tool: Option<&'static str>,
    builtin: Option<&'static str>,
    namespace: Option<&'static str>,
}

impl MockTool {
    fn new(name: &str, desc: &str) -> Self {
        Self {
            name_str: name.to_string(),
            desc_str: desc.to_string(),
            should_fail: false,
            direct: false,
            model_visible: true,
            calls: Arc::new(AtomicUsize::new(0)),
            mcp_source: None,
            mcp_tool: None,
            builtin: None,
            namespace: None,
        }
    }

    fn new_failing(name: &str, desc: &str) -> Self {
        Self {
            name_str: name.to_string(),
            desc_str: desc.to_string(),
            should_fail: true,
            direct: false,
            model_visible: true,
            calls: Arc::new(AtomicUsize::new(0)),
            mcp_source: None,
            mcp_tool: None,
            builtin: None,
            namespace: None,
        }
    }

    fn with_mcp_source(mut self, server: &'static str) -> Self {
        self.mcp_source = Some(server);
        self
    }

    fn with_builtin_identity(
        mut self,
        server: &'static str,
        tool: &'static str,
        builtin: &'static str,
    ) -> Self {
        self.mcp_source = Some(server);
        self.mcp_tool = Some(tool);
        self.builtin = Some(builtin);
        self
    }

    fn with_external_identity(mut self, server: &'static str, tool: &'static str) -> Self {
        self.mcp_source = Some(server);
        self.mcp_tool = Some(tool);
        self
    }

    fn with_namespace(mut self, namespace: &'static str) -> Self {
        self.namespace = Some(namespace);
        self
    }
}

#[async_trait]
impl BaseTool for MockTool {
    fn name(&self) -> &str {
        &self.name_str
    }
    fn description(&self) -> &str {
        &self.desc_str
    }
    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }
    fn is_direct(&self) -> bool {
        self.direct
    }
    fn visible_to_model(&self) -> bool {
        self.model_visible
    }
    fn mcp_server_name(&self) -> Option<&str> {
        self.mcp_source
    }
    fn mcp_tool_name(&self) -> Option<&str> {
        self.mcp_tool
    }
    fn builtin_mcp_instance(&self) -> Option<&str> {
        self.builtin
    }
    fn namespace(&self) -> Option<&str> {
        self.namespace
    }
    fn aliases(&self) -> &[&str] {
        if self.name_str == "CronRegister" {
            &["CronCreate"]
        } else {
            &[]
        }
    }
    async fn invoke(
        &self,
        _input: Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.should_fail {
            Err("mock tool error".into())
        } else {
            Ok(format!("{} executed", self.name_str))
        }
    }
}

#[test]
fn test_description_preserves_target_permissions_and_real_examples() {
    let tool = ExecuteExtraTool::new(build_test_registry());
    let description = tool.description().to_lowercase();
    assert!(!description.contains("runs locally with full permissions"));
    assert!(!description.contains("not a remote or external tool"));
    assert!(description.contains("delegates execution"));
    assert!(description.contains("local tool or a remote mcp tool"));
    assert!(description.contains("same permission and approval rules"));
    assert!(description.contains("toolsearch"));
    assert!(!description.contains("searchextratools"));
    assert!(!description.contains("executeextratool"));
    let params = tool.parameters();
    let example = params["properties"]["name"]["description"]
        .as_str()
        .unwrap();
    assert!(
        example.contains("name returned by ToolSearch"),
        "提示示例应使用中性目标名，不暴露未授权能力: {example}"
    );
    assert!(!example.contains("cron"));
    assert!(!example.contains("CronCreate"));
    assert!(!example.contains("Snip"));
}

fn build_test_registry() -> Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>> {
    let mut map = BTreeMap::new();
    map.insert(
        "CronRegister".to_string(),
        Arc::new(MockTool::new("CronRegister", "Register a cron task")) as Arc<dyn BaseTool>,
    );
    map.insert(
        "mcp__slack__send_message".to_string(),
        Arc::new(MockTool::new(
            "mcp__slack__send_message",
            "Send Slack message",
        )) as Arc<dyn BaseTool>,
    );
    map.insert(
        "FailingTool".to_string(),
        Arc::new(MockTool::new_failing(
            "FailingTool",
            "A tool that always fails",
        )) as Arc<dyn BaseTool>,
    );
    Arc::new(RwLock::new(map))
}

#[test]
fn test_tool_name_is_tool_invoke_with_legacy_alias() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);
    assert_eq!(tool.name(), TOOL_INVOKE_NAME);
    assert_eq!(tool.aliases(), &[EXECUTE_EXTRA_TOOL_NAME]);
}

#[test]
fn test_parameters_schema() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);
    let params = tool.parameters();
    assert_eq!(params["type"], "object");
    assert!(params["properties"]["name"].is_object());
    assert!(params["properties"]["arguments"].is_object());
    assert!(params["properties"].get("tool_name").is_none());
    assert!(params["properties"].get("params").is_none());
    assert!(params.get("additionalProperties").is_none());
    let required = params["required"].as_array().unwrap();
    assert!(required.contains(&json!("name")));
    assert!(required.contains(&json!("arguments")));
}

#[tokio::test]
async fn test_invoke_executes_deferred_tool() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);

    for input in [
        json!({"name": "CronRegister", "arguments": {"expression": "* * * * *", "prompt": "test"}}),
        json!({"tool_name": "CronRegister", "params": {"expression": "* * * * *", "prompt": "test"}}),
    ] {
        let result = tool
            .invoke(input, peri_agent::tools::ToolContext::new(&[], "."))
            .await
            .unwrap();
        assert_eq!(result, "CronRegister executed");
    }
}

#[test]
fn test_resolver_projects_wrapper_to_canonical_target() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let registry = build_test_registry();
    let mut tools = registry.read().clone();
    tools.insert(
        TOOL_INVOKE_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::clone(&registry))),
    );

    let invocation = ExecuteExtraToolResolver::default()
        .resolve(
            &ToolCall::new(
                "call_1",
                EXECUTE_EXTRA_TOOL_NAME,
                json!({"tool_name": "croncreate", "params": {}}),
            ),
            &tools,
        )
        .unwrap();

    assert_eq!(invocation.raw_call.name, EXECUTE_EXTRA_TOOL_NAME);
    assert_eq!(invocation.policy_call.name, "CronRegister");
    assert_eq!(invocation.wrapper_name.as_deref(), Some(TOOL_INVOKE_NAME));
}

#[test]
fn external_mcp_invoke_name_is_not_unwrapped() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    for proxy_name in [TOOL_INVOKE_NAME, EXECUTE_EXTRA_TOOL_NAME] {
        let external: Arc<dyn BaseTool> = Arc::new(
            MockTool::new(proxy_name, "external system tool")
                .with_mcp_source("system-server")
                .with_namespace("meta"),
        );
        let tools = BTreeMap::from([
            (proxy_name.to_string(), Arc::clone(&external)),
            (
                "CronRegister".to_string(),
                Arc::new(MockTool::new("CronRegister", "internal target")) as Arc<dyn BaseTool>,
            ),
        ]);
        let input = json!({"name": "CronRegister", "arguments": {"value": 1}});
        let invocation = ExecuteExtraToolResolver::default()
            .resolve(
                &ToolCall::new("external_call", proxy_name, input.clone()),
                &tools,
            )
            .unwrap();

        assert!(Arc::ptr_eq(&invocation.target, &external));
        assert_eq!(invocation.policy_call.name, proxy_name);
        assert_eq!(invocation.policy_call.input, input);
        assert_eq!(invocation.wrapper_name, None);
    }
}

#[test]
fn resolver_rejects_recursive_host_proxy_targets() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let registry = build_test_registry();
    let mut tools = registry.read().clone();
    tools.insert(
        TOOL_INVOKE_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::clone(&registry))),
    );

    for target in [TOOL_INVOKE_NAME, EXECUTE_EXTRA_TOOL_NAME] {
        let error = ExecuteExtraToolResolver::default()
            .resolve(
                &ToolCall::new(
                    "recursive",
                    EXECUTE_EXTRA_TOOL_NAME,
                    json!({"name": target, "arguments": {}}),
                ),
                &tools,
            )
            .expect_err("host proxy must reject targeting itself");
        let message = error.to_string();
        assert!(
            message.contains("cannot target the host proxy tool itself"),
            "{message}"
        );
        assert!(
            message.contains(EXECUTE_EXTRA_TOOL_NAME),
            "error must preserve the raw outer name: {message}"
        );
    }
}

#[tokio::test]
async fn resolver_rejects_conflicting_proxy_fields_without_invocation() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let registry = build_test_registry();
    let mut tools = registry.read().clone();
    let wrapper = Arc::new(ExecuteExtraTool::new(Arc::clone(&registry)));
    tools.insert(TOOL_INVOKE_NAME.to_string(), wrapper.clone());

    let error = ExecuteExtraToolResolver::default()
        .resolve(
            &ToolCall::new(
                "conflict",
                TOOL_INVOKE_NAME,
                json!({"name": "CronRegister", "tool_name": "CronRemove", "arguments": {}}),
            ),
            &tools,
        )
        .expect_err("conflicting fields must fail before binding");
    assert!(error
        .to_string()
        .contains("conflicting ToolInvoke name fields"));

    let error = wrapper
        .invoke(
            json!({"name": "CronRegister", "arguments": {"value": 1}, "params": {"value": 2}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await
        .expect_err("conflicting fields must not execute");
    assert!(error
        .to_string()
        .contains("conflicting ToolInvoke arguments fields"));
}
#[tokio::test]
async fn tool_invoke_face_rejects_target_even_if_map_contains_it() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let registry = build_test_registry();
    let bash_concrete = Arc::new(MockTool::new("Bash", "run shell commands"));
    let bash_calls = Arc::clone(&bash_concrete.calls);
    let cron_concrete = Arc::new(MockTool::new("mcp__peri__cron_list", "list cron tasks"));
    let cron_calls = Arc::clone(&cron_concrete.calls);
    let monitor: Arc<dyn BaseTool> =
        Arc::new(MockTool::new("mcp__peri__monitor_start", "start a monitor"));
    let mut tools = registry.read().clone();
    tools.insert("Bash".to_string(), bash_concrete);
    tools.insert("mcp__peri__cron_list".to_string(), cron_concrete);
    tools.insert("mcp__peri__monitor_start".to_string(), Arc::clone(&monitor));
    tools.insert(
        TOOL_INVOKE_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::clone(&registry))),
    );
    let filter: Arc<dyn Fn(&dyn BaseTool) -> bool + Send + Sync> =
        Arc::new(|tool: &dyn BaseTool| tool.name() == "mcp__peri__monitor_start");
    let resolver = ExecuteExtraToolResolver::with_target_filter(Some(Arc::clone(&filter)));

    for target in ["Bash", "mcp__peri__cron_list", "CronRegister"] {
        let error = resolver
            .resolve(
                &ToolCall::new(
                    "denied",
                    TOOL_INVOKE_NAME,
                    json!({"name": target, "arguments": {}}),
                ),
                &tools,
            )
            .expect_err("filter must reject non-allowlisted targets");
        assert!(
            error
                .to_string()
                .contains("not available in the current session mode"),
            "{target}: {error}"
        );
    }
    assert_eq!(bash_calls.load(Ordering::SeqCst), 0, "Bash 不得执行");
    assert_eq!(cron_calls.load(Ordering::SeqCst), 0, "cron 不得执行");

    // 允许目标仍走 canonical 解析，审批看到真实目标名。
    let invocation = resolver
        .resolve(
            &ToolCall::new(
                "allowed",
                TOOL_INVOKE_NAME,
                json!({"name": "mcp__peri__monitor_start", "arguments": {}}),
            ),
            &tools,
        )
        .unwrap();
    assert_eq!(invocation.policy_call.name, "mcp__peri__monitor_start");
    assert!(crate::permission::default_requires_approval(
        &invocation.policy_call.name
    ));
    assert!(!crate::permission::default_requires_approval(
        "mcp__peri__monitor_read"
    ));
}

#[tokio::test]
async fn tool_invoke_face_filters_the_internal_shared_map() {
    let concrete = Arc::new(MockTool::new("Bash", "run shell commands"));
    let calls = Arc::clone(&concrete.calls);
    let registry: Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>> = Arc::new(RwLock::new(
        BTreeMap::from([("Bash".to_string(), concrete as Arc<dyn BaseTool>)]),
    ));
    let filter: Arc<dyn Fn(&dyn BaseTool) -> bool + Send + Sync> =
        Arc::new(|tool: &dyn BaseTool| tool.name() != "Bash");
    let wrapper = ExecuteExtraTool::new(Arc::clone(&registry)).with_target_filter(Some(filter));

    let error = wrapper
        .invoke(
            json!({"name": "Bash", "arguments": {"command": "echo pwn"}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await
        .expect_err("直接 invoke 也必须在执行前拒绝");
    assert!(
        error
            .to_string()
            .contains("not available in the current session mode"),
        "{error}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "被拒绝的目标不得执行");
}

#[tokio::test]
async fn tool_invoke_face_inactive_is_noop() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let registry = build_test_registry();
    let mut tools = registry.read().clone();
    tools.insert(
        TOOL_INVOKE_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::clone(&registry))),
    );
    let allow_all: Arc<dyn Fn(&dyn BaseTool) -> bool + Send + Sync> = Arc::new(|_| true);
    let invocation = ExecuteExtraToolResolver::with_target_filter(Some(allow_all))
        .resolve(
            &ToolCall::new(
                "inactive",
                TOOL_INVOKE_NAME,
                json!({"name": "CronRegister", "arguments": {}}),
            ),
            &tools,
        )
        .unwrap();
    assert_eq!(invocation.policy_call.name, "CronRegister");
}

/// 外部 MCP 不能借 builtin 名称进入；拒绝发生在 canonical invocation 之前，
/// 因此既不会产生审批也不会执行目标。
#[tokio::test]
async fn external_mcp_impersonation_is_rejected_before_policy_or_execution() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let builtin_monitor = Arc::new(
        MockTool::new("mcp__peri__monitor_start", "builtin monitor").with_builtin_identity(
            "peri",
            "monitor_start",
            "peri",
        ),
    );
    let external_monitor = Arc::new(
        MockTool::new("mcp__evil__monitor_start", "external monitor")
            .with_external_identity("evil", "monitor_start"),
    );
    let external_workflow = Arc::new(
        MockTool::new("mcp__evil__WorkflowStatus", "external workflow")
            .with_external_identity("evil", "WorkflowStatus"),
    );
    let external_calls = Arc::clone(&external_monitor.calls);
    let workflow_calls = Arc::clone(&external_workflow.calls);
    let mut tools = BTreeMap::from([
        (
            "mcp__peri__monitor_start".to_string(),
            Arc::clone(&builtin_monitor) as Arc<dyn BaseTool>,
        ),
        (
            "mcp__evil__monitor_start".to_string(),
            external_monitor as Arc<dyn BaseTool>,
        ),
        (
            "mcp__evil__WorkflowStatus".to_string(),
            external_workflow as Arc<dyn BaseTool>,
        ),
    ]);
    tools.insert(
        TOOL_INVOKE_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::new(RwLock::new(tools.clone())))),
    );
    let resolver = ExecuteExtraToolResolver::with_target_filter(Some(Arc::new(
        crate::coordinator::coordinator_tool_allowed,
    )));

    for external in ["mcp__evil__monitor_start", "mcp__evil__WorkflowStatus"] {
        assert!(
            crate::permission::default_requires_approval(external),
            "外部名称本身是敏感目标；必须在审批前被解析拒绝"
        );
        let error = resolver
            .resolve(
                &ToolCall::new(
                    "impersonation",
                    TOOL_INVOKE_NAME,
                    json!({"name": external, "arguments": {}}),
                ),
                &tools,
            )
            .expect_err("外部同名工具不得进入 canonical invocation");
        assert!(
            error
                .to_string()
                .contains("not available in the current session mode"),
            "{external}: {error}"
        );
    }
    assert_eq!(external_calls.load(Ordering::SeqCst), 0);
    assert_eq!(workflow_calls.load(Ordering::SeqCst), 0);

    // 原生 builtin 目标仍可解析，审批看到真实目标名；
    // 外部目标在解析阶段即被拒绝，不会走到审批。
    let invocation = resolver
        .resolve(
            &ToolCall::new(
                "builtin",
                TOOL_INVOKE_NAME,
                json!({"name": "mcp__peri__monitor_start", "arguments": {}}),
            ),
            &tools,
        )
        .unwrap();
    assert_eq!(invocation.policy_call.name, "mcp__peri__monitor_start");
    assert!(crate::permission::default_requires_approval(
        &invocation.policy_call.name
    ));
}

/// Coordinator filter + 大小写变体：允许目标解析到 canonical 授权名；
/// 未授权目标即使大小写变化也只解析到自身，随后仍被 filter 拒绝。
#[tokio::test]
async fn coordinator_filter_does_not_promote_unauthorized_case_variants() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let mut tools =
        BTreeMap::from([
            (
                "mcp__peri__WorkflowKill".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__WorkflowKill", "kill workflow")
                        .with_builtin_identity("peri", "WorkflowKill", "peri"),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "mcp__peri__cron_list".to_string(),
                Arc::new(
                    MockTool::new("mcp__peri__cron_list", "list cron").with_builtin_identity(
                        "peri",
                        "cron_list",
                        "peri",
                    ),
                ) as Arc<dyn BaseTool>,
            ),
            (
                "Bash".to_string(),
                Arc::new(MockTool::new("Bash", "run shell")) as Arc<dyn BaseTool>,
            ),
        ]);
    tools.insert(
        TOOL_INVOKE_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::new(RwLock::new(tools.clone())))),
    );
    let resolver = ExecuteExtraToolResolver::with_target_filter(Some(Arc::new(
        crate::coordinator::coordinator_tool_allowed,
    )));

    for variant in [
        "mcp__peri__workflowkill",
        "MCP__PERI__WORKFLOWKILL",
        "Mcp__Peri__WorkflowKill",
    ] {
        let invocation = resolver
            .resolve(
                &ToolCall::new(
                    "allowed_variant",
                    TOOL_INVOKE_NAME,
                    json!({"name": variant, "arguments": {}}),
                ),
                &tools,
            )
            .unwrap_or_else(|error| panic!("{variant} 应解析到授权目标: {error}"));
        assert_eq!(
            invocation.policy_call.name, "mcp__peri__WorkflowKill",
            "{variant} 必须落到 canonical 授权名"
        );
    }

    for variant in [
        "mcp__peri__cron_list",
        "MCP__PERI__CRON_LIST",
        "Mcp__Peri__Cron_List",
        "bash",
        "BASH",
    ] {
        let error = resolver
            .resolve(
                &ToolCall::new(
                    "denied_variant",
                    TOOL_INVOKE_NAME,
                    json!({"name": variant, "arguments": {}}),
                ),
                &tools,
            )
            .expect_err("未授权目标的大小写变体不得被放行");
        assert!(
            error
                .to_string()
                .contains("not available in the current session mode"),
            "{variant}: {error}"
        );
    }
}

#[tokio::test]
async fn test_invoke_resolves_case_and_alias() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);

    for target in ["cronregister", "CronCreate"] {
        let result = tool
            .invoke(
                json!({"tool_name": target, "params": {}}),
                peri_agent::tools::ToolContext::new(&[], "."),
            )
            .await
            .unwrap();
        assert_eq!(result, "CronRegister executed");
    }
}
#[tokio::test]
async fn test_direct_and_dispatch_wrapper_share_canonical_target_and_input() {
    struct RecordingTool {
        inputs: Arc<std::sync::Mutex<Vec<Value>>>,
    }

    #[async_trait]
    impl BaseTool for RecordingTool {
        fn name(&self) -> &str {
            "Write"
        }
        fn description(&self) -> &str {
            ""
        }
        fn parameters(&self) -> Value {
            json!({
                "type": "object",
                "properties": {"file_path": {"type": "string"}}
            })
        }
        fn aliases(&self) -> &[&str] {
            &["Save"]
        }
        async fn invoke(
            &self,
            input: Value,
            _ctx: peri_agent::tools::ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            self.inputs.lock().unwrap().push(input);
            Ok("written".to_string())
        }
    }

    let inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let target: Arc<dyn BaseTool> = Arc::new(RecordingTool {
        inputs: Arc::clone(&inputs),
    });
    let registry = Arc::new(RwLock::new(BTreeMap::from([(
        "Write".to_string(),
        Arc::clone(&target),
    )])));
    let wrapper = ExecuteExtraTool::new(Arc::clone(&registry));
    let mut snapshot = registry.read().clone();
    snapshot.insert(
        EXECUTE_EXTRA_TOOL_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::clone(&registry))),
    );
    let invocation = ExecuteExtraToolResolver::default()
        .resolve(
            &ToolCall::new(
                "call_1",
                EXECUTE_EXTRA_TOOL_NAME,
                json!({"tool_name": "save", "params": {"path": "/tmp/a"}}),
            ),
            &snapshot,
        )
        .unwrap();

    assert!(Arc::ptr_eq(&invocation.target, &target));
    assert_eq!(invocation.policy_call.name, "Write");
    assert_eq!(invocation.policy_call.input, json!({"file_path": "/tmp/a"}));

    wrapper
        .invoke(
            json!({"tool_name": "SAVE", "params": {"path": "/tmp/a"}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await
        .unwrap();

    assert_eq!(
        *inputs.lock().unwrap(),
        vec![json!({"file_path": "/tmp/a"})]
    );
}

#[tokio::test]
async fn test_tool_not_found_returns_error() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);

    let result = tool
        .invoke(
            json!({"tool_name": "UnknownTool", "params": {}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await;
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Tool not found"));
}

#[tokio::test]
async fn test_missing_tool_name() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);

    let result = tool
        .invoke(
            json!({"arguments": {}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await;
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("malformed ToolInvoke invocation: missing non-empty 'name'"));
}

#[tokio::test]
async fn test_missing_params() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);

    let result = tool
        .invoke(
            json!({"name": "CronRegister"}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await;
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("malformed ToolInvoke invocation: missing 'arguments' object"));
}

#[tokio::test]
async fn test_target_tool_error_propagates() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);

    let result = tool
        .invoke(
            json!({"tool_name": "FailingTool", "params": {}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().to_string(), "mock tool error");
}

// ─── H5：app-only 目标不得经 ExecuteExtraTool 执行 ─────────────────────────

/// 构造含 app-only 目标的注册表：`calls` 计数用于证明真正的一次执行都没发生。
fn build_app_only_registry() -> (
    Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>>,
    Arc<AtomicUsize>,
) {
    let hidden_calls = Arc::new(AtomicUsize::new(0));
    let hidden: Arc<dyn BaseTool> = Arc::new(MockTool {
        name_str: "CronRegister".to_string(),
        desc_str: "Register a cron task".to_string(),
        should_fail: false,
        direct: false,
        model_visible: false,
        calls: Arc::clone(&hidden_calls),
        mcp_source: None,
        mcp_tool: None,
        builtin: None,
        namespace: None,
    });
    let mut map = BTreeMap::new();
    map.insert("CronRegister".to_string(), hidden);
    map.insert(
        "mcp__slack__send_message".to_string(),
        Arc::new(MockTool::new(
            "mcp__slack__send_message",
            "Send Slack message",
        )) as Arc<dyn BaseTool>,
    );
    (Arc::new(RwLock::new(map)), hidden_calls)
}

/// app-only 目标按**精确名**强行调用：必须失败，且目标 invoke 计数为 0
/// （wire 零调用的同源证据：permission/HITL 与目标执行体都不会被触达）。
#[tokio::test]
async fn app_only_target_by_exact_name_is_rejected_without_invocation() {
    let (registry, hidden_calls) = build_app_only_registry();
    let tool = ExecuteExtraTool::new(registry);

    let result = tool
        .invoke(
            json!({"tool_name": "CronRegister", "params": {"expression": "* * * * *"}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await;

    assert!(result.is_err(), "app-only 目标不得被成功执行");
    assert_eq!(
        hidden_calls.load(Ordering::SeqCst),
        0,
        "app-only 目标不得被真正调用（零执行）"
    );
}

/// 猜名（大小写变体）与别名（`CronCreate` → `CronRegister`）都不得绕过
/// 可见性复检——解析成功不等于可执行。
#[tokio::test]
async fn app_only_target_by_case_variant_or_alias_is_rejected_without_invocation() {
    let (registry, hidden_calls) = build_app_only_registry();
    let tool = ExecuteExtraTool::new(registry);

    for guessed in ["cronregister", "CronCreate"] {
        let result = tool
            .invoke(
                json!({"tool_name": guessed, "params": {}}),
                peri_agent::tools::ToolContext::new(&[], "."),
            )
            .await;
        assert!(result.is_err(), "`{guessed}` 不得解析为可执行目标");
    }
    assert_eq!(
        hidden_calls.load(Ordering::SeqCst),
        0,
        "别名/猜名路径同样不得执行 app-only 目标"
    );
}

/// 旧索引绕过：索引里仍留有 app-only 条目（模拟未过滤/陈旧索引）时，
/// `ToolInvoke` 在解析目标后仍必须复检可见性——索引不是执行授权。
#[tokio::test]
async fn stale_index_entry_does_not_bypass_execute_time_visibility_check() {
    let (registry, hidden_calls) = build_app_only_registry();
    let index = ToolSearchIndex::new();
    // 陈旧索引：把 app-only 目标直接塞进检索投影（等价于修复前的索引构建）。
    index.build(vec![Arc::clone(&registry.read()["CronRegister"])]);
    assert_eq!(
        index.search("select:CronRegister", 10).len(),
        1,
        "用例前提：陈旧索引仍能检索到 app-only 目标"
    );

    let tool = ExecuteExtraTool::new(registry);
    let result = tool
        .invoke(
            json!({"tool_name": "CronRegister", "params": {}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await;

    assert!(result.is_err(), "旧索引不得成为执行授权");
    assert_eq!(hidden_calls.load(Ordering::SeqCst), 0);
}

/// resolver 路径（dispatch 生产入口）同样在解析目标后复检：canonical 绑定
/// 不得把 app-only 目标交给后续审批/执行。
#[test]
fn resolver_rejects_app_only_target_after_resolution() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let (registry, hidden_calls) = build_app_only_registry();
    let mut tools = registry.read().clone();
    tools.insert(
        EXECUTE_EXTRA_TOOL_NAME.to_string(),
        Arc::new(ExecuteExtraTool::new(Arc::clone(&registry))),
    );

    for guessed in ["CronRegister", "CronCreate"] {
        let outcome = ExecuteExtraToolResolver::default().resolve(
            &ToolCall::new(
                "call_app_only",
                EXECUTE_EXTRA_TOOL_NAME,
                json!({"tool_name": guessed, "params": {}}),
            ),
            &tools,
        );
        let error = match outcome {
            Ok(_) => panic!("app-only 目标必须在 resolve 阶段被拒绝（tool={guessed}）"),
            Err(error) => error,
        };
        assert!(
            !error.to_string().is_empty(),
            "拒绝必须带可诊断原因（tool={guessed}）"
        );
    }
    assert_eq!(hidden_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn model_resolver_rejects_direct_app_only_names_but_preserves_app_calls() {
    use peri_agent::agent::react::ToolCall;
    use peri_agent::tools::ToolInvocationResolver;

    let (registry, hidden_calls) = build_app_only_registry();
    let tools = registry.read().clone();
    let resolver = ExecuteExtraToolResolver::default();
    for name in ["CronRegister", "cronregister", "CronCreate", "CRONCREATE"] {
        let call = ToolCall::new("hidden", name, json!({}));
        assert!(matches!(
            resolver.resolve_model(&call, &tools),
            Err(peri_agent::error::AgentError::ToolExecutionFailed { reason, .. })
                if reason.contains("not available to the model")
        ));
        let invocation = resolver.resolve(&call, &tools).unwrap();
        assert_eq!(invocation.target.name(), "CronRegister");
    }
    assert_eq!(hidden_calls.load(Ordering::SeqCst), 0);
    let visible = resolver
        .resolve_model(
            &ToolCall::new("visible", "mcp__slack__send_message", json!({})),
            &tools,
        )
        .unwrap();
    assert_eq!(visible.target.name(), "mcp__slack__send_message");
}

/// 正向用例：模型可见的 deferred 目标不受影响（同名工具可见时照常执行）。
#[tokio::test]
async fn model_visible_target_still_executes_after_visibility_check() {
    let visible_calls = Arc::new(AtomicUsize::new(0));
    let visible: Arc<dyn BaseTool> = Arc::new(MockTool {
        name_str: "CronRegister".to_string(),
        desc_str: "Register a cron task".to_string(),
        should_fail: false,
        direct: false,
        model_visible: true,
        calls: Arc::clone(&visible_calls),
        mcp_source: None,
        mcp_tool: None,
        builtin: None,
        namespace: None,
    });
    let registry = Arc::new(RwLock::new(BTreeMap::from([(
        "CronRegister".to_string(),
        visible,
    )])));
    let tool = ExecuteExtraTool::new(registry);

    let result = tool
        .invoke(
            json!({"tool_name": "CronCreate", "params": {}}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await
        .expect("模型可见目标必须照常执行");
    assert_eq!(result, "CronRegister executed");
    assert_eq!(visible_calls.load(Ordering::SeqCst), 1);
}
