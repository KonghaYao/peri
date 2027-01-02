// Responsibility-specific cases share the original test namespace and fixtures.

/// Both properties are real API fields: approval must describe the same input
/// that the target receives, including any approved change to `path`.
async fn assert_dual_path_schema_survives_dispatch(
    approved_path: Option<&str>,
    wrapper_name: Option<&str>,
) {
    type InputTrace = Arc<parking_lot::Mutex<Vec<(&'static str, serde_json::Value)>>>;
    struct DualPathTool(InputTrace);

    #[async_trait::async_trait]
    impl BaseTool for DualPathTool {
        fn name(&self) -> &str {
            "DualPath"
        }
        fn description(&self) -> &str {
            "Uses path and file_path as distinct optional fields"
        }
        fn parameters(&self) -> serde_json::Value {
            json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "file_path": {"type": "string"}
            }})
        }
        async fn invoke(
            &self,
            input: serde_json::Value,
            _ctx: crate::tools::ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            self.0.lock().push(("invoke", input));
            Ok("executed".into())
        }
    }

    // Use the production binding seam: policy/events see the target, while the
    // transcript must retain the model's original wrapper request for pairing.
    struct Wrapper(Arc<dyn BaseTool>);
    #[async_trait::async_trait]
    impl BaseTool for Wrapper {
        fn name(&self) -> &str {
            "ExecuteExtraTool"
        }
        fn description(&self) -> &str {
            "binds the fixture's canonical target"
        }
        fn parameters(&self) -> serde_json::Value {
            json!({"type": "object", "properties": {
                "name": {"type": "string"},
                "arguments": {"type": "object"},
                "tool_name": {"type": "string"}, "params": {"type": "object"}
            }})
        }
        fn bind_invocation(
            &self,
            input: serde_json::Value,
        ) -> Result<
            Option<crate::tools::BoundToolInvocation>,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            let policy_input = input
                .get("arguments")
                .or_else(|| input.get("params"))
                .cloned()
                .unwrap_or_default();
            Ok(Some(crate::tools::BoundToolInvocation {
                policy_name: self.0.name().into(),
                policy_input,
                target: Arc::clone(&self.0),
            }))
        }
        async fn invoke(
            &self,
            _input: serde_json::Value,
            _ctx: crate::tools::ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            panic!("dispatch must invoke the bound target")
        }
    }

    struct ApprovePath {
        trace: InputTrace,
        replacement: Option<String>,
    }
    #[async_trait::async_trait]
    impl Middleware for ApprovePath {
        fn name(&self) -> &str {
            "ApprovePath"
        }
        async fn before_tools_batch(
            &self,
            _state: &mut dyn hook_state::BeforeToolState,
            calls: &[ToolCall],
        ) -> Vec<crate::error::AgentResult<ToolCall>> {
            calls
                .iter()
                .cloned()
                .map(|mut call| {
                    self.trace.lock().push(("approval", call.input.clone()));
                    if let Some(path) = &self.replacement {
                        call.input["path"] = json!(path);
                    }
                    Ok(call)
                })
                .collect()
        }
    }

    let trace: InputTrace = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let mut ctx = make_test_ctx();
    let (bus, mut events) = crate::agent::events_v2::EventBus::new(Default::default());
    ctx.runtime.event_bus = Arc::new(bus);
    let target: Arc<dyn BaseTool> = Arc::new(DualPathTool(Arc::clone(&trace)));
    ctx.runtime.tools.write().insert(
        wrapper_name.unwrap_or("DualPath").into(),
        if wrapper_name.is_some() {
            Arc::new(Wrapper(target))
        } else {
            target
        },
    );
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(ApprovePath {
        trace: Arc::clone(&trace),
        replacement: approved_path.map(str::to_owned),
    }));
    ctx.runtime.middleware_chain = Arc::new(chain);
    let call_input = match wrapper_name {
        Some("ExecuteExtraTool") => {
            json!({"tool_name": "DualPath", "params": {"path": "requested/root"}})
        }
        Some(_) => json!({"name": "DualPath", "arguments": {"path": "requested/root"}}),
        None => json!({"path": "requested/root"}),
    };
    let raw_call = ToolCall::new("dual-path", wrapper_name.unwrap_or("DualPath"), call_input);
    let reasoning = Reasoning::with_tools("", vec![raw_call.clone()]);
    // 真实模型路径会带上本条 assistant 消息；审批补发的 ToolStarted 必须携带同一
    // 身份，TUI 才能在纯工具轮次建立可淘汰归属。
    let source_message = crate::messages::BaseMessage::ai_with_tool_calls(
        "",
        vec![crate::messages::ToolCallRequest::new(
            raw_call.id.clone(),
            raw_call.name.clone(),
            raw_call.input.clone(),
        )],
    );
    let source_message_id = source_message.id();
    let mut reasoning = reasoning;
    reasoning.source_message = Some(source_message);
    let catalog = ctx
        .runtime
        .tool_catalog
        .pin_working_tools(&ctx.runtime.tools.read())
        .expect("the pin working tools fixture result is required for this assertion");
    let outcome = crate::agent::stages::tool_dispatch::dispatch_tools(
        &ctx,
        &reasoning,
        &catalog,
        &CancellationToken::new(),
    )
    .await
    .expect("valid declared input must dispatch");
    assert_eq!(outcome.results.len(), 1);
    assert!(!outcome.results[0].1.is_error);
    assert_eq!(
        *trace.lock(),
        vec![
            ("approval", json!({"path": "requested/root"})),
            (
                "invoke",
                json!({"path": approved_path.unwrap_or("requested/root")})
            ),
        ],
        "dispatch must not reinterpret a declared field after policy approval"
    );
    let transcript = ctx.session.transcript.read();
    let messages = transcript.visible_messages();
    let raw = &messages[0].tool_calls()[0];
    assert_eq!(raw.id, raw_call.id);
    assert_eq!(raw.name, raw_call.name);
    assert_eq!(
        raw.arguments, raw_call.input,
        "approval must not rewrite the model's source call"
    );
    assert_eq!(outcome.results[0].1.tool_call_id, raw_call.id);
    let starts: Vec<_> = std::iter::from_fn(|| events.try_render())
        .filter_map(|event| match event {
            RenderEvent::ToolStarted {
                tool_call_id,
                name,
                input,
                origin_message_id,
                origin_readable,
                ..
            } => Some((
                tool_call_id,
                name,
                input,
                origin_message_id,
                origin_readable,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        starts,
        vec![(
            raw_call.id,
            "DualPath".into(),
            json!({"path": approved_path.unwrap_or("requested/root")}),
            Some(source_message_id),
            Some(true),
        )],
        "审批通过后补发的 ToolStarted 必须描述同一 approved target input，并携带 assistant 消息身份与可回读标记"
    );
}

#[tokio::test]
async fn test_dispatch_preserves_dual_path_schema_after_approval() {
    assert_dual_path_schema_survives_dispatch(None, None).await;
}

#[tokio::test]
async fn test_dispatch_preserves_approved_replacement_of_declared_path() {
    assert_dual_path_schema_survives_dispatch(Some("approved/root"), None).await;
}

#[tokio::test]
async fn test_approved_wrapper_started_uses_edited_target_input() {
    assert_dual_path_schema_survives_dispatch(Some("approved/root"), Some("ExecuteExtraTool"))
        .await;
    assert_dual_path_schema_survives_dispatch(Some("approved/root"), Some("ToolInvoke")).await;
}

/// 审批拒绝同样补发 ToolStarted（随后 ToolEnded）：必须携带真实 assistant 消息
/// 身份，否则 TUI 只能把拒绝卡片记为不可淘汰的未归属正文。
#[tokio::test]
async fn test_approval_rejection_started_carries_origin_message_id() {
    use crate::agent::events_v2::{EventBus, RenderEvent};

    struct EchoTool;
    #[async_trait::async_trait]
    impl BaseTool for EchoTool {
        fn name(&self) -> &str {
            "Bash"
        }
        fn description(&self) -> &str {
            "approval rejection fixture"
        }
        fn parameters(&self) -> serde_json::Value {
            json!({"type": "object"})
        }
        async fn invoke(
            &self,
            _input: serde_json::Value,
            _ctx: crate::tools::ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            panic!("rejected call must not execute")
        }
    }

    struct RejectAll;
    #[async_trait::async_trait]
    impl Middleware for RejectAll {
        fn name(&self) -> &str {
            "RejectAll"
        }
        async fn before_tools_batch(
            &self,
            _state: &mut dyn hook_state::BeforeToolState,
            calls: &[ToolCall],
        ) -> Vec<crate::error::AgentResult<ToolCall>> {
            calls
                .iter()
                .map(|call| {
                    Err(AgentError::ToolRejected {
                        tool: call.name.clone(),
                        reason: "user rejected".to_string(),
                        cause: peri_acp_types::error::ToolRejectionCause::UserRejected,
                    })
                })
                .collect()
        }
    }

    let (bus, mut events) = EventBus::new(Default::default());
    let mut ctx = make_test_ctx();
    ctx.runtime.event_bus = Arc::new(bus);
    ctx.runtime
        .tools
        .write()
        .insert("Bash".into(), Arc::new(EchoTool));
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(RejectAll));
    ctx.runtime.middleware_chain = Arc::new(chain);

    let call = ToolCall::new("call-rejected", "Bash", json!({"command": "true"}));
    let source_message = crate::messages::BaseMessage::ai_with_tool_calls(
        "",
        vec![crate::messages::ToolCallRequest::new(
            call.id.clone(),
            call.name.clone(),
            call.input.clone(),
        )],
    );
    let source_message_id = source_message.id();
    let mut reasoning = Reasoning::with_tools("", vec![call]);
    reasoning.source_message = Some(source_message);
    let catalog = ctx
        .runtime
        .tool_catalog
        .pin_working_tools(&ctx.runtime.tools.read())
        .expect("the pin working tools fixture result is required for this assertion");
    let outcome = crate::agent::stages::tool_dispatch::dispatch_tools(
        &ctx,
        &reasoning,
        &catalog,
        &CancellationToken::new(),
    )
    .await
    .expect("rejected call settles as a tool error");
    assert_eq!(outcome.results.len(), 1);
    assert!(outcome.results[0].1.is_error);

    let mut started_origin = None;
    let mut ended = false;
    while let Some(event) = events.try_render() {
        match event {
            RenderEvent::ToolStarted {
                tool_call_id,
                origin_message_id,
                origin_readable,
                ..
            } if tool_call_id == "call-rejected" => {
                started_origin = Some((origin_message_id, origin_readable));
            }
            RenderEvent::ToolEnded {
                tool_call_id,
                is_error,
                ..
            } if tool_call_id == "call-rejected" => {
                assert!(is_error);
                ended = true;
            }
            _ => {}
        }
    }
    assert_eq!(
        started_origin,
        Some((Some(source_message_id), Some(true))),
        "审批拒绝补发的 ToolStarted 必须携带 assistant 消息身份与可回读标记"
    );
    assert!(ended, "rejection must emit ToolEnded");
}

/// §12.4 同一个工具的三次调用，只能靠调用 ID 配对，不能依赖完成顺序或工具名。
#[tokio::test]
async fn mixed_approval_reversed_parallel_results_reach_next_reason_by_id() {
    use crate::agent::react::{ReactLLM, StreamingContext};
    use crate::agent::stages::reason::run_reason;
    use crate::agent::stages::ReasonInput;
    use peri_acp_types::error::ToolRejectionCause;
    use tokio::sync::{Barrier, Notify};

    struct RejectMiddle;
    #[async_trait::async_trait]
    impl Middleware for RejectMiddle {
        fn name(&self) -> &str {
            "RejectMiddle"
        }

        async fn before_tools_batch(
            &self,
            _state: &mut dyn hook_state::BeforeToolState,
            calls: &[ToolCall],
        ) -> Vec<AgentResult<ToolCall>> {
            assert_eq!(calls.len(), 3);
            calls
                .iter()
                .map(|call| {
                    if call.id == "blocked" {
                        Err(AgentError::ToolRejected {
                            tool: call.name.clone(),
                            reason: "denied middle call".into(),
                            cause: ToolRejectionCause::UserRejected,
                        })
                    } else {
                        Ok(call.clone())
                    }
                })
                .collect()
        }

        async fn after_tools_batch(
            &self,
            _state: &mut dyn hook_state::AfterToolsBatchState,
            results: &[(ToolCall, ToolResult)],
        ) -> AgentResult<()> {
            assert_eq!(
                results
                    .iter()
                    .map(|(call, _)| call.id.as_str())
                    .collect::<Vec<_>>(),
                ["slow", "blocked", "fast"],
                "only resolved calls participate in the batch hook"
            );
            Ok(())
        }
    }

    struct Probe {
        both_started: Barrier,
        fast_finished: Notify,
        invoked: parking_lot::Mutex<Vec<String>>,
        completed: parking_lot::Mutex<Vec<String>>,
    }
    #[async_trait::async_trait]
    impl BaseTool for Probe {
        fn name(&self) -> &str {
            "ParallelProbe"
        }
        fn description(&self) -> &str {
            "records completion order"
        }
        fn parameters(&self) -> serde_json::Value {
            json!({"type":"object","properties":{"label":{"type":"string"}}})
        }

        async fn invoke(
            &self,
            input: serde_json::Value,
            _ctx: crate::tools::ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            let label = input["label"].as_str().unwrap();
            self.invoked.lock().push(label.into());
            assert_ne!(label, "blocked");
            self.both_started.wait().await;
            if label == "slow" {
                self.fast_finished.notified().await;
            }
            self.completed.lock().push(label.into());
            if label == "fast" {
                self.fast_finished.notify_one();
            }
            Ok(format!("result-{label}"))
        }
    }

    #[derive(Default)]
    struct NextRequest(parking_lot::Mutex<Vec<BaseMessage>>);
    #[async_trait::async_trait]
    impl ReactLLM for NextRequest {
        async fn generate_reasoning(
            &self,
            messages: &[BaseMessage],
            _tools: &[&dyn BaseTool],
            _streaming: Option<StreamingContext>,
        ) -> AgentResult<Reasoning> {
            *self.0.lock() = messages.to_vec();
            Ok(Reasoning::with_answer("", "done"))
        }
        fn model_name(&self) -> String {
            "next-request".into()
        }
    }

    let mut ctx = make_test_ctx();
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("run the batch"));
    let tool = Arc::new(Probe {
        both_started: Barrier::new(2),
        fast_finished: Notify::new(),
        invoked: Default::default(),
        completed: Default::default(),
    });
    ctx.runtime
        .tools
        .write()
        .insert(tool.name().into(), tool.clone());
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(RejectMiddle));
    ctx.runtime.middleware_chain = Arc::new(chain);
    let next = Arc::new(NextRequest::default());
    ctx.runtime.llm = next.clone();
    let order = ["slow", "blocked", "missing", "fast"];
    let calls = order
        .into_iter()
        .map(|label| {
            let name = if label == "missing" {
                "Absent"
            } else {
                tool.name()
            };
            ToolCall::new(label, name, json!({"label": label}))
        })
        .collect();
    let reasoning = Reasoning::with_tools("", calls);
    let catalog = ctx
        .runtime
        .tool_catalog
        .pin_working_tools(&ctx.runtime.tools.read())
        .unwrap();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        crate::agent::stages::tool_dispatch::dispatch_tools(
            &ctx,
            &reasoning,
            &catalog,
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("approved calls must reach the barrier concurrently")
    .unwrap();

    let mut invoked = tool.invoked.lock().clone();
    invoked.sort();
    assert_eq!(invoked, ["fast", "slow"]);
    assert_eq!(*tool.completed.lock(), ["fast", "slow"]);
    assert_eq!(
        outcome
            .results
            .iter()
            .map(|(call, _)| call.id.as_str())
            .collect::<Vec<_>>(),
        order
    );
    assert_eq!(
        ctx.compact
            .consecutive_failures
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the last requested call succeeded"
    );
    for (call, result) in &outcome.results {
        assert_eq!(call.id, result.tool_call_id);
        assert_eq!(
            result.is_error,
            matches!(call.id.as_str(), "blocked" | "missing")
        );
        if call.id == "blocked" {
            assert_eq!(
                result.rejection_cause,
                Some(ToolRejectionCause::UserRejected)
            );
        } else if call.id == "missing" {
            assert!(result.rejection_cause.is_none());
        } else {
            assert_eq!(result.output, format!("result-{}", call.id));
        }
    }

    let transcript = ctx.session.transcript.read().visible_snapshot();
    let ordered_ids = |messages: &[BaseMessage]| {
        messages
            .iter()
            .filter_map(|message| match message {
                BaseMessage::Tool { tool_call_id, .. } => Some(tool_call_id.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(ordered_ids(&transcript), order);
    run_reason(ReasonInput {
        context: ctx,
        has_tool_calls: true,
    })
    .await
    .unwrap();
    let messages = next.0.lock();
    assert_eq!(ordered_ids(&messages), order);
    let mut receipts = BTreeMap::new();
    for message in messages.iter() {
        if let BaseMessage::Tool {
            tool_call_id,
            is_error,
            ..
        } = message
        {
            assert!(receipts
                .insert(tool_call_id.as_str(), (*is_error, message.content()))
                .is_none());
        }
    }
    assert_eq!(receipts.len(), 4);
    assert_eq!(receipts["slow"], (false, "result-slow".to_string()));
    assert_eq!(receipts["fast"], (false, "result-fast".to_string()));
    assert!(receipts["blocked"].0 && !receipts["blocked"].1.is_empty());
    assert!(receipts["missing"].0 && !receipts["missing"].1.is_empty());
}

#[tokio::test]
async fn lost_mcp_reply_retains_unknown_execution_and_replay_warning() {
    struct LostReply;

    #[async_trait::async_trait]
    impl BaseTool for LostReply {
        fn name(&self) -> &str {
            "Write"
        }
        fn mcp_server_name(&self) -> Option<&str> {
            Some("workspace")
        }
        fn description(&self) -> &str {
            ""
        }
        fn parameters(&self) -> serde_json::Value {
            json!({})
        }
        async fn invoke(
            &self,
            input: serde_json::Value,
            ctx: crate::tools::ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            if input["denied"] == true {
                *ctx.mcp_dispatch_started.unwrap() = false;
                return Err(std::io::Error::other("admission closed").into());
            }
            Err(std::io::Error::other("transport disconnected").into())
        }
    }

    let ctx = make_test_ctx();
    ctx.runtime
        .tools
        .write()
        .insert("Write".into(), Arc::new(LostReply));
    let catalog = ctx
        .runtime
        .tool_catalog
        .pin_working_tools(&ctx.runtime.tools.read())
        .unwrap();
    let batch = Reasoning::with_tools(
        "",
        vec![
            ToolCall::new("write", "Write", json!({})),
            ToolCall::new("local", "Write", json!({"denied": true})),
        ],
    );
    let outcome = super::dispatch_tools(&ctx, &batch, &catalog, &CancellationToken::new())
        .await
        .unwrap();
    let result = &outcome.results[0].1;
    assert!(result.is_error);
    assert!(result.output.contains("transport disconnected"));
    assert!(result.output.contains("before attempting another write"));
    let local = &outcome.results[1].1;
    assert!(local.is_error && local.output.contains("admission closed"));
    assert!(!local.output.contains("before attempting another write"));
    assert!(local.execution.is_none());
    let history = ctx
        .session
        .transcript
        .read()
        .visible_model_messages()
        .unwrap();
    let BaseMessage::Tool {
        execution: Some(evidence),
        is_error: true,
        ..
    } = &history[1]
    else {
        panic!("the tool error must carry durable evidence");
    };
    assert_eq!(evidence.status, crate::tools::ToolExecutionStatus::Unknown);
}

#[tokio::test]
async fn read_only_mcp_failure_keeps_plain_error_without_write_warning() {
    struct LostRead;

    #[async_trait::async_trait]
    impl BaseTool for LostRead {
        fn name(&self) -> &str {
            "Read"
        }
        fn mcp_server_name(&self) -> Option<&str> {
            Some("workspace")
        }
        fn may_have_side_effects(&self) -> bool {
            false
        }
        fn description(&self) -> &str {
            ""
        }
        fn parameters(&self) -> serde_json::Value {
            json!({})
        }
        async fn invoke(
            &self,
            _input: serde_json::Value,
            _ctx: crate::tools::ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            Err(std::io::Error::other("transport disconnected").into())
        }
    }

    let ctx = make_test_ctx();
    ctx.runtime
        .tools
        .write()
        .insert("Read".into(), Arc::new(LostRead));
    let catalog = ctx
        .runtime
        .tool_catalog
        .pin_working_tools(&ctx.runtime.tools.read())
        .unwrap();
    let batch = Reasoning::with_tools("", vec![ToolCall::new("read", "Read", json!({}))]);
    let outcome = super::dispatch_tools(&ctx, &batch, &catalog, &CancellationToken::new())
        .await
        .unwrap();
    let result = &outcome.results[0].1;
    assert!(result.is_error);
    assert!(result.output.contains("transport disconnected"));
    assert!(!result.output.contains("before attempting another write"));
    assert!(result.execution.is_none());
}

#[tokio::test]
async fn unplayable_or_mismatched_assistant_cannot_authorize_a_write() {
    use crate::messages::{ContentBlock, MessageContent, ToolCallRequest};
    let ctx = make_test_ctx();
    let catalog = ctx.runtime.tool_catalog.snapshot();
    let cancel = CancellationToken::new();
    for (input, content) in [
        (json!(null), MessageContent::text("")),
        (json!({}), MessageContent::Raw(vec![])),
        (
            json!({}),
            MessageContent::Blocks(vec![ContentBlock::Unknown(json!({"type":"unsupported"}))]),
        ),
        (
            json!({}),
            MessageContent::Blocks(vec![ContentBlock::tool_result(
                "id",
                vec![ContentBlock::ProviderState {
                    provider: "openai_responses".into(),
                    data: json!({}),
                }],
                false,
            )]),
        ),
        (
            json!({}),
            MessageContent::Blocks(vec![ContentBlock::tool_use(
                "id",
                "Write",
                json!({"other": true}),
            )]),
        ),
    ] {
        let call = ToolCall::new("id", "Write", input.clone());
        let mut batch = Reasoning::with_tools("", vec![call]);
        batch.source_message = Some(BaseMessage::ai_with_tool_calls(
            content,
            vec![ToolCallRequest::new("id", "Write", input)],
        ));
        assert!(matches!(
            super::dispatch_tools(&ctx, &batch, &catalog, &cancel).await,
            Err(AgentError::LlmError(_))
        ));
        assert!(ctx.session.transcript.read().is_empty());
    }
}

#[tokio::test]
async fn embedded_calls_must_match_the_whole_batch_in_replay_order() {
    use crate::messages::{ContentBlock, MessageContent, ToolCallRequest};

    let first = ContentBlock::tool_use("a", "Read", json!({}));
    let second = ContentBlock::tool_use("b", "Read", json!({}));
    let redacted = ContentBlock::Unknown(json!({"type":"redacted_reasoning", "data":"opaque"}));
    for (blocks, valid) in [
        (vec![first.clone()], false),
        (vec![second.clone(), first.clone()], false),
        (vec![first.clone(), first.clone()], false),
        (
            vec![
                ContentBlock::reasoning_with_signature("checking", "signature"),
                redacted,
                first,
                ContentBlock::text("then"),
                second,
            ],
            true,
        ),
        (
            vec![ContentBlock::ProviderState {
                provider: "other".into(),
                data: json!({}),
            }],
            true,
        ),
    ] {
        let ctx = make_test_ctx();
        ctx.runtime
            .tools
            .write()
            .insert("Read".into(), Arc::new(read_schema_tool()));
        let catalog = ctx
            .runtime
            .tool_catalog
            .pin_working_tools(&ctx.runtime.tools.read())
            .unwrap();
        let ids = ["a", "b"];
        let mut batch = Reasoning::with_tools(
            "",
            ids.map(|id| ToolCall::new(id, "Read", json!({}))).into(),
        );
        batch.source_message = Some(BaseMessage::ai_with_tool_calls(
            MessageContent::Blocks(blocks),
            ids.map(|id| ToolCallRequest::new(id, "Read", json!({})))
                .into(),
        ));
        let outcome =
            super::dispatch_tools(&ctx, &batch, &catalog, &CancellationToken::new()).await;
        if valid {
            let results = outcome.unwrap().results;
            assert_eq!(results.len(), 2);
            assert!(results.iter().all(|(_, result)| !result.is_error));
        } else {
            assert!(matches!(outcome, Err(AgentError::LlmError(_))));
            assert!(ctx.session.transcript.read().is_empty());
        }
    }
}
