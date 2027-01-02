use super::async_trait;
use super::default_requires_approval;
use super::hook_state;
use super::AgentError;
use super::ApprovalDecision;
use super::Arc;
use super::AutoClassifier;
use super::Classification;
use super::InteractionContext;
use super::InteractionResponse;
use super::PermissionMiddleware;
use super::PermissionMode;
use super::SharedPermissionMode;
use super::ToolCall;
use super::TrustedInteractionOwner;
use super::UserInteractionBroker;
use peri_agent::messages::BaseMessage;
use peri_agent::middleware::capabilities::{BeforeToolState, BoundToolOrigin, StateView};
use peri_agent::middleware::Middleware as _;
use std::sync::Mutex;

struct RejectBroker;

#[async_trait]
impl UserInteractionBroker for RejectBroker {
    async fn request(
        &self,
        _owner: TrustedInteractionOwner,
        ctx: InteractionContext,
    ) -> InteractionResponse {
        match ctx {
            InteractionContext::Approval { items } => InteractionResponse::Decisions(
                items
                    .iter()
                    .map(|_| ApprovalDecision::Reject {
                        reason: "用户拒绝".to_string(),
                        source: None,
                    })
                    .collect(),
            ),
            _ => InteractionResponse::Decisions(vec![]),
        }
    }
}

/// 测试用可信归属（模型 turn）：本文件验证审批判定链，归属取自 fixture 声明的
/// turn 身份，不涉及归属裁决。
fn test_owner() -> TrustedInteractionOwner {
    TrustedInteractionOwner::model(
        "session-test",
        peri_acp_types::session::ExecutionBinding {
            turn_id: peri_acp_types::session::TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        },
    )
}

fn make_tool_call(name: &str) -> ToolCall {
    ToolCall::new("test-id", name, serde_json::json!({}))
}

fn mcp_origin(name: &str, builtin: bool) -> Option<hook_state::BoundToolOrigin> {
    Some(hook_state::BoundToolOrigin {
        mcp_server_name: Some("source".to_string()),
        mcp_tool_name: Some(name.to_string()),
        builtin_mcp_instance: builtin.then(|| "workspace".to_string()),
    })
}

struct BoundState {
    origin: BoundToolOrigin,
}

impl StateView for BoundState {
    fn execution_binding(&self) -> Option<peri_acp_types::session::ExecutionBinding> {
        Some(peri_acp_types::session::ExecutionBinding {
            turn_id: peri_acp_types::session::TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        })
    }

    fn session_id(&self) -> Option<&str> {
        Some("session-test")
    }
    fn cwd(&self) -> &str {
        "/tmp"
    }
    fn messages(&self) -> &[BaseMessage] {
        &[]
    }
    fn current_step(&self) -> Option<usize> {
        Some(0)
    }
}

impl BeforeToolState for BoundState {
    fn tool_origin(&self, call_id: &str) -> Option<BoundToolOrigin> {
        (call_id == "test-id").then(|| self.origin.clone())
    }
}

/// [回归测试] 外部 MCP 的原名 Read 不得继承内置 Read 的免审批规则。
#[tokio::test]
async fn test_external_raw_read_requires_approval() {
    let mw = PermissionMiddleware::new(Arc::new(RejectBroker), default_requires_approval);
    let call = make_tool_call("Read");
    let mut state = BoundState {
        origin: mcp_origin("Read", false).unwrap(),
    };
    let results = mw.before_tools_batch(&mut state, &[call]).await;
    assert!(matches!(&results[0], Err(AgentError::ToolRejected { tool, .. }) if tool == "Read"));
}

/// [回归测试] AcceptEdit 只自动批准本地编辑能力，外部同名 Write 仍需审批。
#[tokio::test]
async fn test_accept_edit_does_not_auto_approve_external_raw_write() {
    let mw = PermissionMiddleware::with_shared_mode(
        Arc::new(RejectBroker),
        default_requires_approval,
        SharedPermissionMode::new(PermissionMode::AcceptEdit),
        None,
    );
    let call = make_tool_call("Write");
    let results = mw
        .process_batch_with_origins(
            &[call],
            &[mcp_origin("Write", false)],
            Some(&test_owner()),
            None,
        )
        .await;
    assert!(matches!(&results[0], Err(AgentError::ToolRejected { tool, .. }) if tool == "Write"));
}

#[tokio::test]
async fn test_builtin_raw_read_keeps_read_policy() {
    let mw = PermissionMiddleware::new(Arc::new(RejectBroker), default_requires_approval);
    let call = make_tool_call("Read");
    let results = mw
        .process_batch_with_origins(
            &[call],
            &[mcp_origin("Read", true)],
            Some(&test_owner()),
            None,
        )
        .await;
    assert_eq!(results[0].as_ref().unwrap().name, "Read");
}

#[tokio::test]
async fn test_external_raw_artifact_cannot_inherit_builtin_no_approval() {
    let mw = PermissionMiddleware::new(Arc::new(RejectBroker), default_requires_approval);
    let call = make_tool_call("artifact");
    let results = mw
        .process_batch_with_origins(
            &[call],
            &[mcp_origin("artifact", false)],
            Some(&test_owner()),
            None,
        )
        .await;
    assert!(
        matches!(&results[0], Err(AgentError::ToolRejected { tool, .. }) if tool == "artifact")
    );
}

struct RecordingClassifier(Mutex<Vec<String>>);

#[test]
fn classifier_context_uses_explicit_approval_facts_and_tool_identity() {
    struct ApprovalFacts {
        session: Option<&'static str>,
        binding: peri_acp_types::session::ExecutionBinding,
        step: Option<usize>,
    }
    impl StateView for ApprovalFacts {
        fn execution_binding(&self) -> Option<peri_acp_types::session::ExecutionBinding> {
            Some(self.binding.clone())
        }
        fn session_id(&self) -> Option<&str> {
            self.session
        }
        fn cwd(&self) -> &str {
            "/tmp"
        }
        fn messages(&self) -> &[BaseMessage] {
            &[]
        }
        fn current_step(&self) -> Option<usize> {
            self.step
        }
    }
    let mut facts = ApprovalFacts {
        session: Some("session-a"),
        binding: peri_acp_types::session::ExecutionBinding {
            turn_id: peri_acp_types::session::TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        },
        step: Some(3),
    };
    let call = make_tool_call("Shell");
    let context = super::classifier_context(&facts, &call).unwrap();
    assert_eq!(context.owner, "session-a");
    assert_eq!(context.execution, facts.binding.attempt_id.to_string());
    assert_eq!(context.call, "auto-classify:3:test-id");
    facts.step = None;
    assert!(super::classifier_context(&facts, &call).is_none());
    facts.step = Some(3);
    facts.session = None;
    assert!(super::classifier_context(&facts, &call).is_none());
}

#[async_trait]
impl AutoClassifier for RecordingClassifier {
    async fn classify(&self, tool_name: &str, _tool_input: &serde_json::Value) -> Classification {
        self.0.lock().unwrap().push(tool_name.to_string());
        Classification::Allow
    }
}

#[tokio::test]
async fn test_auto_mode_classifies_external_mcp_with_server_and_wire_identity() {
    let classifier = Arc::new(RecordingClassifier(Mutex::new(Vec::new())));
    let mw = PermissionMiddleware::with_shared_mode(
        Arc::new(RejectBroker),
        default_requires_approval,
        SharedPermissionMode::new(PermissionMode::AutoMode),
        Some(classifier.clone()),
    );
    let call = make_tool_call("Write");
    let external = mw
        .process_batch_with_origins(
            std::slice::from_ref(&call),
            &[mcp_origin("Write", false)],
            Some(&test_owner()),
            None,
        )
        .await;
    let builtin = mw
        .process_batch_with_origins(
            &[call],
            &[mcp_origin("Write", true)],
            Some(&test_owner()),
            None,
        )
        .await;
    assert!(external[0].is_ok());
    assert!(builtin[0].is_ok());
    let names = classifier.0.lock().unwrap();
    assert_eq!(names.len(), 2);
    let external: serde_json::Value = serde_json::from_str(&names[0]).unwrap();
    assert_eq!(external["kind"], "external_mcp");
    assert_eq!(external["server"], "source");
    assert_eq!(external["wire_tool"], "Write");
    assert_eq!(names[1], "Write");
}

#[tokio::test]
async fn bound_direct_and_deferred_targets_keep_their_approval_policy() {
    let mw = PermissionMiddleware::new(Arc::new(RejectBroker), default_requires_approval);
    let owner = test_owner();
    for (capability, wire_tool, expected_builtin_approval) in [
        ("workspace", "Read", false),
        ("workspace", "Write", true),
        ("cron", "cron_list", false),
        ("cron", "cron_register", true),
    ] {
        let model_name = peri_acp_types::builtin_mcp::model_tool_name_of(capability, wire_tool)
            .expect("fixture tool must be declared");
        let call = make_tool_call(model_name);
        let mut origin = BoundToolOrigin {
            mcp_server_name: Some("source".to_owned()),
            mcp_tool_name: Some(wire_tool.to_owned()),
            builtin_mcp_instance: Some(capability.to_owned()),
        };
        let builtin = mw
            .process_batch_with_origins(
                std::slice::from_ref(&call),
                &[Some(origin.clone())],
                Some(&owner),
                None,
            )
            .await;
        assert_eq!(
            builtin[0].is_err(),
            expected_builtin_approval,
            "{model_name}"
        );

        // Identical spelling, including a builtin's deferred model name, does
        // not grant an external target the builtin's approval policy.
        origin.builtin_mcp_instance = None;
        let external = mw
            .process_batch_with_origins(&[call], &[Some(origin)], Some(&owner), None)
            .await;
        assert!(
            matches!(&external[0], Err(AgentError::ToolRejected { tool, .. }) if tool == model_name)
        );
    }
}

// ─── Scoped external-MCP approval (`Bypass` + declared servers) ──────────────

struct CountingBroker(std::sync::atomic::AtomicUsize);

#[async_trait]
impl UserInteractionBroker for CountingBroker {
    async fn request(
        &self,
        _owner: TrustedInteractionOwner,
        ctx: InteractionContext,
    ) -> InteractionResponse {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match ctx {
            InteractionContext::Approval { items } => InteractionResponse::Decisions(
                items
                    .iter()
                    .map(|_| ApprovalDecision::Approve { source: None })
                    .collect(),
            ),
            _ => InteractionResponse::Decisions(vec![]),
        }
    }
}

fn scoped_mode(servers: &[&str]) -> Arc<SharedPermissionMode> {
    let mode = SharedPermissionMode::new(PermissionMode::Bypass);
    mode.set_mcp_approval_servers(servers.iter().map(|server| (*server).to_owned()));
    mode
}

/// 声明了范围但绑定来源缺失（`mcp_origin` = None）时，MCP 调用必须进入审批，
/// 不能按 Bypass 静默执行。
#[tokio::test]
async fn a_scoped_mcp_call_without_a_binding_enters_approval_instead_of_bypassing() {
    let broker = Arc::new(CountingBroker(std::sync::atomic::AtomicUsize::new(0)));
    let mw = PermissionMiddleware::with_shared_mode(
        Arc::clone(&broker) as Arc<dyn UserInteractionBroker>,
        default_requires_approval,
        scoped_mode(&["declared"]),
        None,
    );
    let call = make_tool_call("mcp__declared__write");
    let results = mw
        .process_batch_with_origins(&[call], &[None], Some(&test_owner()), None)
        .await;
    assert!(
        results[0].is_ok(),
        "the approving broker must be consulted: {:?}",
        results[0]
    );
    assert_eq!(broker.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// 声明范围和 broker 都不存在时，来源缺失的 MCP 调用显式 `PolicyDenied`。
#[tokio::test]
async fn a_scoped_mcp_call_without_a_broker_is_policy_denied() {
    let mw = PermissionMiddleware::with_scope_only(scoped_mode(&["declared"]));
    let call = make_tool_call("mcp__declared__write");
    let results = mw
        .process_batch_with_origins(&[call], &[None], Some(&test_owner()), None)
        .await;
    assert!(matches!(
        &results[0],
        Err(AgentError::ToolRejected {
            cause: peri_acp_types::error::ToolRejectionCause::PolicyDenied,
            ..
        })
    ));
}

/// 有效 `ToolInvoke` 指向 MCP 目标、外层来源缺失时同样 fail-closed。
#[tokio::test]
async fn a_scoped_tool_invoke_targeting_mcp_enters_approval_without_a_binding() {
    let broker = Arc::new(CountingBroker(std::sync::atomic::AtomicUsize::new(0)));
    let mw = PermissionMiddleware::with_shared_mode(
        Arc::clone(&broker) as Arc<dyn UserInteractionBroker>,
        default_requires_approval,
        scoped_mode(&["declared"]),
        None,
    );
    let call = ToolCall::new(
        "test-id",
        "ToolInvoke",
        serde_json::json!({ "name": "mcp__declared__write", "arguments": {} }),
    );
    let results = mw
        .process_batch_with_origins(&[call], &[None], Some(&test_owner()), None)
        .await;
    assert!(results[0].is_ok(), "{:?}", results[0]);
    assert_eq!(broker.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// 未声明范围时 Bypass 行为不变：没有 broker、没有来源也照常放行。
#[tokio::test]
async fn an_empty_scope_keeps_bypass_unchanged() {
    let mw =
        PermissionMiddleware::with_scope_only(SharedPermissionMode::new(PermissionMode::Bypass));
    let call = make_tool_call("mcp__declared__write");
    let results = mw
        .process_batch_with_origins(&[call], &[None], Some(&test_owner()), None)
        .await;
    assert!(results[0].is_ok());
}

fn bound_origin(server: &str, tool: &str) -> Option<BoundToolOrigin> {
    Some(BoundToolOrigin {
        mcp_server_name: Some(server.to_owned()),
        mcp_tool_name: Some(tool.to_owned()),
        builtin_mcp_instance: None,
    })
}

/// 同一批次混合「声明 server 的调用」与「免审批调用」：只有前者进入审批，
/// 逐调用判定，不是整批升级。
#[tokio::test]
async fn a_mixed_batch_only_escalates_the_calls_inside_the_declared_range() {
    let broker = Arc::new(CountingBroker(std::sync::atomic::AtomicUsize::new(0)));
    let mw = PermissionMiddleware::with_shared_mode(
        Arc::clone(&broker) as Arc<dyn UserInteractionBroker>,
        default_requires_approval,
        scoped_mode(&["declared"]),
        None,
    );
    let calls = vec![
        ToolCall::new("mixed-1", "mcp__declared__write", serde_json::json!({})),
        ToolCall::new(
            "mixed-2",
            "read_file",
            serde_json::json!({ "path": "/tmp/x" }),
        ),
        ToolCall::new("mixed-3", "mcp__other__read", serde_json::json!({})),
    ];
    let origins = vec![
        bound_origin("declared", "write"),
        None,
        bound_origin("other", "read"),
    ];
    let results = mw
        .process_batch_with_origins(&calls, &origins, Some(&test_owner()), None)
        .await;
    assert!(
        results.iter().all(Result::is_ok),
        "the approving broker must not fail the batch: {results:?}"
    );
    assert_eq!(
        broker.0.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "only the declared server's call asks a human"
    );
}

/// 同名工具绑定在未声明的 server 上不触发审批：判定按绑定来源，不按工具名。
#[tokio::test]
async fn an_undeclared_server_does_not_trigger_the_broker_for_the_same_tool_name() {
    let broker = Arc::new(CountingBroker(std::sync::atomic::AtomicUsize::new(0)));
    let mw = PermissionMiddleware::with_shared_mode(
        Arc::clone(&broker) as Arc<dyn UserInteractionBroker>,
        default_requires_approval,
        scoped_mode(&["declared"]),
        None,
    );
    let undeclared = ToolCall::new("same-name-1", "mcp__write", serde_json::json!({}));
    let results = mw
        .process_batch_with_origins(
            &[undeclared],
            &[bound_origin("other", "write")],
            Some(&test_owner()),
            None,
        )
        .await;
    assert!(results[0].is_ok(), "{:?}", results[0]);
    assert_eq!(broker.0.load(std::sync::atomic::Ordering::SeqCst), 0);

    let declared = ToolCall::new("same-name-2", "mcp__write", serde_json::json!({}));
    let results = mw
        .process_batch_with_origins(
            &[declared],
            &[bound_origin("declared", "write")],
            Some(&test_owner()),
            None,
        )
        .await;
    assert!(results[0].is_ok(), "{:?}", results[0]);
    assert_eq!(broker.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// scope-only 实例只约束声明范围内的外部 MCP：Default/Auto/AcceptEdit 下
/// 本地敏感工具仍按子链基线放行，不因无 broker 被连带拒绝。
#[tokio::test]
async fn scope_only_passes_non_scoped_local_tools_in_every_mode() {
    for mode in [
        PermissionMode::Default,
        PermissionMode::AcceptEdit,
        PermissionMode::AutoMode,
        PermissionMode::Bypass,
    ] {
        let shared = SharedPermissionMode::new(mode);
        shared.set_mcp_approval_servers(["declared".to_owned()]);
        let mw = PermissionMiddleware::with_scope_only(shared);
        for tool in ["Bash", "Write", "Edit"] {
            let call = make_tool_call(tool);
            let results = mw
                .process_batch_with_origins(&[call], &[None], Some(&test_owner()), None)
                .await;
            assert!(
                results[0].is_ok(),
                "{mode:?} {tool} 不应被 scope-only 拒绝: {:?}",
                results[0]
            );
        }
    }
}

/// 命中声明范围的外部 MCP 在无 broker 时所有模式都 fail-closed（含 AcceptEdit）。
#[tokio::test]
async fn scope_only_denies_scoped_external_mcp_in_every_mode() {
    for mode in [
        PermissionMode::Default,
        PermissionMode::AcceptEdit,
        PermissionMode::AutoMode,
        PermissionMode::Bypass,
    ] {
        let shared = SharedPermissionMode::new(mode);
        shared.set_mcp_approval_servers(["declared".to_owned()]);
        let mw = PermissionMiddleware::with_scope_only(shared);
        let call = make_tool_call("mcp__declared__write");
        let results = mw
            .process_batch_with_origins(
                &[call],
                &[bound_origin("declared", "write")],
                Some(&test_owner()),
                None,
            )
            .await;
        assert!(
            matches!(
                &results[0],
                Err(AgentError::ToolRejected {
                    cause: peri_acp_types::error::ToolRejectionCause::PolicyDenied,
                    ..
                })
            ),
            "{mode:?} 范围内调用必须 PolicyDenied: {:?}",
            results[0]
        );
    }
}

/// AcceptEdit 下声明范围的外部 MCP 也必须先走审批，不得被编辑/模式分支放行。
#[tokio::test]
async fn accept_edit_asks_the_broker_for_scoped_external_mcp() {
    let broker = Arc::new(CountingBroker(std::sync::atomic::AtomicUsize::new(0)));
    let shared = SharedPermissionMode::new(PermissionMode::AcceptEdit);
    shared.set_mcp_approval_servers(["declared".to_owned()]);
    let mw = PermissionMiddleware::with_shared_mode(
        Arc::clone(&broker) as Arc<dyn UserInteractionBroker>,
        default_requires_approval,
        shared,
        None,
    );
    let call = make_tool_call("mcp__declared__write");
    let results = mw
        .process_batch_with_origins(
            &[call],
            &[bound_origin("declared", "write")],
            Some(&test_owner()),
            None,
        )
        .await;
    assert!(results[0].is_ok(), "{:?}", results[0]);
    assert_eq!(broker.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}
