use super::Arc;
use super::EchoLLM;
use super::HostFixture;
use super::SubAgentTool;
use peri_agent::tools::BaseTool as _;
use peri_agent::tools::{EffectiveToolError, EffectiveToolErrorCode};

#[test]
fn test_agent_schema_only_promises_supported_inputs() {
    let tool = super::make_subagent_tool(vec![]);
    let params = tool.parameters();
    let props = params["properties"].as_object().unwrap();
    assert!(!props.contains_key("name"));
    assert!(!props.contains_key("isolation"));
    assert!(props["description"]["description"]
        .as_str()
        .unwrap()
        .contains("仅在省略 prompt"));
    assert!(
        !props.contains_key("cwd"),
        "cwd 参数已移除：子 Agent 恒继承父 Workspace"
    );
    let model_desc = props["model"]["description"].as_str().unwrap();
    assert!(model_desc.contains("resume uses the current definition's model"));
    assert!(model_desc.contains("Ignored when fork=true"));
    assert!(model_desc.contains("Omit it by default"));
    assert!(model_desc.contains("explorer"));
    assert!(model_desc.contains("small-window profile like sonnet"));
    assert!(!model_desc.contains("original execution context"));
    let prompt_desc = props["prompt"]["description"].as_str().unwrap();
    assert!(prompt_desc.contains(
        "immediately return confirmed findings plus explicit unknowns without calling more tools"
    ));
    let send_only_desc = props["send_only"]["description"].as_str().unwrap();
    assert!(send_only_desc.contains("no further tool calls"));
    let tool_desc = tool.description();
    assert!(tool_desc.contains("不保留先前的 model override"));
    assert!(tool_desc.contains("参数也被忽略"));
    assert!(tool_desc.contains("**Default: omit `model`**"));
    assert!(tool_desc.contains("explorer and other read-only review roles"));
    assert!(tool_desc.contains("small-window profile like `sonnet`"));
    assert!(tool_desc.contains("Do not ask for additional evidence or line-number proof"));
    assert!(tool_desc.contains("do not modify those files concurrently"));
    assert!(!tool_desc.contains("original execution context"));
}

/// [回归测试] 非 null isolation 曾被静默忽略；所有派发路径须在副作用前拒绝。
#[tokio::test]
async fn test_isolation_rejected_before_any_dispatch() {
    let host = HostFixture::open("fixture-isolation-rejection").await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let tool = host.bind(SubAgentTool::new(
        Arc::new(vec![]),
        None,
        Arc::new(move |_| {
            observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::subagent::test_support::fixture_source(Arc::new(EchoLLM), "fixture-scripted")
        }),
        host.cwd.clone(),
    ));
    let before = host
        .fixture
        .facade()
        .list_children(&host.parent_id)
        .await
        .unwrap();
    for mode in [
        serde_json::json!({"subagent_type": "test-agent"}),
        serde_json::json!({"fork": true}),
        serde_json::json!({"resume_thread_id": uuid::Uuid::now_v7().to_string()}),
    ] {
        for isolation in [
            serde_json::json!("worktree"),
            serde_json::json!(1),
            serde_json::json!({}),
            serde_json::json!(false),
        ] {
            let mut input = mode.clone();
            input["prompt"] = serde_json::json!("不得执行");
            input["run_in_background"] = serde_json::json!(true);
            input["isolation"] = isolation;
            let error = tool.invoke(input, host.context(&[])).await.unwrap_err();
            let typed = error.downcast_ref::<EffectiveToolError>().unwrap();
            assert_eq!(typed.code, EffectiveToolErrorCode::InvalidInput);
            assert!(typed.message.contains("isolation is not supported"));
        }
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        host.fixture
            .facade()
            .list_children(&host.parent_id)
            .await
            .unwrap()
            .len(),
        before.len()
    );
}

/// [回归测试] 子 Agent 恒绑定父 Workspace：cwd 输入被忽略（不校验、不拒绝），
/// schema 也不再声明该参数。
#[test]
fn test_cwd_is_ignored_and_not_part_of_the_schema() {
    let tool = super::make_subagent_tool(vec![]);
    assert!(tool.parameters()["properties"].get("cwd").is_none());
    let dir = tempfile::tempdir().unwrap();
    let foreign = tempfile::tempdir().unwrap();
    for mode in [
        serde_json::json!({"subagent_type": "test-agent"}),
        serde_json::json!({"fork": true}),
        serde_json::json!({"resume_thread_id": uuid::Uuid::now_v7().to_string()}),
    ] {
        for cwd in [
            serde_json::json!(foreign.path().to_str().unwrap()),
            serde_json::json!(dir.path().join("missing").to_str().unwrap()),
            serde_json::json!(""),
        ] {
            let mut input = mode.clone();
            input["prompt"] = serde_json::json!("continue");
            input["cwd"] = cwd;
            super::super::invocation::InvocationArgs::parse(&input)
                .expect("cwd 输入不再参与解析校验");
        }
    }
}
