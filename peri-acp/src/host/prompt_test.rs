use crate::host::prompt::prompt_turn::execution_failure_to_acp_error;
use crate::host::prompt::prompt_turn::ACP_TURN_EXECUTION_FAILED_CODE;

/// legacy `_peri/attempt` 与队列路径共用同一 fail-closed 语义：未协商
/// `pluginSelections` 时非空选择必须在轮次开始前拒绝，缺省/null 仍为空。
#[test]
fn test_legacy_prompt_plugin_selections_require_negotiated_capability() {
    use peri_acp_types::session::PluginSelection;
    use peri_acp_types::PeriCaps;

    let selections = vec![PluginSelection::new("alpha")];
    let error = crate::host::prompt::prompt_turn::ensure_plugin_selections_negotiated(
        &selections,
        PeriCaps::default(),
    )
    .expect_err("未协商能力时必须拒绝非空选择");
    assert_eq!(error.code, -32602, "{error:?}");

    let negotiated = PeriCaps {
        event_schema: Some(2),
        user_input_queue: true,
        user_input_queue_plugin_selections: true,
        ..PeriCaps::default()
    };
    assert!(
        crate::host::prompt::prompt_turn::ensure_plugin_selections_negotiated(
            &selections,
            negotiated
        )
        .is_ok(),
        "已协商能力时保留合法选择"
    );
    assert!(
        crate::host::prompt::prompt_turn::ensure_plugin_selections_negotiated(
            &[],
            PeriCaps::default()
        )
        .is_ok(),
        "空选择不需要能力协商"
    );
}

/// stdio 部署过滤 rewind/clear：stdio（true）命中 rewind/clear 返回 true。
#[test]
fn test_stdio_filters_rewind_and_clear_only_when_stdio() {
    // stdio 开启：rewind / clear（含别名解析后的 fullname）被过滤。
    assert!(crate::host::prompt::prompt_turn::stdio_filters_command(
        "core:rewind",
        true
    ));
    assert!(crate::host::prompt::prompt_turn::stdio_filters_command(
        "core:clear",
        true
    ));
    // 其它命令不过滤。
    assert!(!crate::host::prompt::prompt_turn::stdio_filters_command(
        "core:compact",
        true
    ));
    assert!(!crate::host::prompt::prompt_turn::stdio_filters_command(
        "core:loop",
        true
    ));
    assert!(!crate::host::prompt::prompt_turn::stdio_filters_command(
        "core:cron",
        true
    ));
    // 非 stdio（TUI/print）：一律不过滤，rewind/clear 照常作为命令。
    assert!(!crate::host::prompt::prompt_turn::stdio_filters_command(
        "core:rewind",
        false
    ));
    assert!(!crate::host::prompt::prompt_turn::stdio_filters_command(
        "core:clear",
        false
    ));
}

/// [AsyncContinuation] 续跑不吞 recall：clone 而非 mem::take，保留在
/// SessionState 给后续用户 prompt；续跑结束也不覆盖（不改变保留值）。
#[test]
fn test_continuation_recall_not_consumed_or_overwritten() {
    let prior_recall = vec!["上一轮留给用户 prompt 的 recall".to_string()];

    // 续跑读取：clone（不 take），SessionState 值保持不变
    let mut state_recall = prior_recall.clone();
    let incoming = crate::host::prompt::prompt_turn::take_recall_for_turn(&mut state_recall, true);
    assert_eq!(
        incoming, prior_recall,
        "续跑注入侧取到 clone（供 executor 判定后丢弃，不注入）"
    );
    assert_eq!(
        state_recall, prior_recall,
        "续跑不得 take recall——必须保留给后续用户 prompt"
    );

    // 续跑结束：不回写（result recall 不覆盖保留值）
    let continuation_result_recall = vec!["续跑产生的 recall".to_string()];
    if crate::host::prompt::prompt_turn::recall_overwrite_allowed(true) {
        state_recall = continuation_result_recall.clone();
    }
    assert_eq!(
        state_recall, prior_recall,
        "续跑结束不得改变 SessionState.recall_items"
    );

    // 对照：用户 prompt 正常 take + 回写
    let mut user_state_recall = prior_recall.clone();
    let user_incoming =
        crate::host::prompt::prompt_turn::take_recall_for_turn(&mut user_state_recall, false);
    assert_eq!(user_incoming, prior_recall);
    assert!(
        user_state_recall.is_empty(),
        "用户 prompt 应 take 掉 recall"
    );
    if crate::host::prompt::prompt_turn::recall_overwrite_allowed(false) {
        user_state_recall = vec!["本轮新 recall".to_string()];
    }
    assert_eq!(user_state_recall, vec!["本轮新 recall".to_string()]);
}

// ── ACP 结果投影 ───────────────────────────────────────────────────────────
//
// 测外部协议行为（`run_prompt` 尾部的 wire 形态决定），不断言内部局部变量：
// fatal → `Err(AcpError)`（code/message/data 契约）；cancel / max-iterations /
// end-turn → 成功 `AttemptResult`。`ExecutionFailureKind` 穷尽映射 + 脱敏
// 消息基线一并固定。
mod wire_projection {
    use peri_acp_types::error::AgentError;
    use peri_acp_types::session::ExecutionFailure;
    use peri_acp_types::session::ExecutionFailureKind;
    use peri_acp_types::session::EXECUTION_FAILURE_FALLBACK_MESSAGE;

    use super::ACP_TURN_EXECUTION_FAILED_CODE;

    #[test]
    fn complete_error_details_survive_acp_projection() {
        let causes = vec!["DNS lookup token=fixture failed".to_string()];
        let diagnostic =
            peri_model::ModelErrorDiagnostic::from_parts(peri_model::ModelErrorDiagnosticParts {
                category: peri_model::ModelErrorCategory::HttpStatus,
                status: Some(500),
                provider: Some("https://provider.example?token=fixture"),
                request_id: Some("request-fixture"),
                transport: None,
                protocol: None,
                retry_attempts: None,
                retry_kind: None,
                message: Some("upstream token=fixture failed"),
                body: Some("{\"api_key\":\"fixture\"}"),
                causes: &causes,
            })
            .expect("valid diagnostic");
        let failure = ExecutionFailure {
            kind: ExecutionFailureKind::LlmHttp,
            public_message: "upstream failed".into(),
            http_status: Some(500),
            diagnostic: Some(Box::new(diagnostic)),
            error_category: Some("http_status".into()),
            causes: causes.clone(),
        };
        let wire = super::execution_failure_to_acp_error(&failure);
        let data = wire.data.expect("error data");
        assert_eq!(data["error_category"], "http_status");
        assert_eq!(data["causes"], serde_json::json!(causes));
        assert_eq!(
            data["diagnostic"]["message"],
            "upstream token=fixture failed"
        );
        assert_eq!(data["diagnostic"]["body"], "{\"api_key\":\"fixture\"}");
        assert_eq!(data["diagnostic"]["causes"], data["causes"]);
    }

    #[test]
    fn non_model_causes_survive_acp_projection() {
        let failure = ExecutionFailure {
            kind: ExecutionFailureKind::Internal,
            public_message: "storage failed".into(),
            http_status: None,
            diagnostic: None,
            error_category: Some("storage".into()),
            causes: vec!["SQL token=fixture failed\nconnection reset".into()],
        };
        let data = super::execution_failure_to_acp_error(&failure)
            .data
            .unwrap();
        assert_eq!(data["error_category"], "storage");
        assert_eq!(
            data["causes"][0],
            "SQL token=fixture failed\nconnection reset"
        );
        assert!(data.get("diagnostic").is_none());
    }

    /// [回归测试] 恢复耗尽沿用标准 ACP fatal 投影，诊断不能在边界丢失。
    #[test]
    fn test_stream_recovery_exhausted_acp_diagnostic() {
        let error = AgentError::StreamRecoveryExhausted {
            attempts: 3,
            source: peri_model::ModelError::stream_interrupted(
                Some("anthropic"),
                Some("req-partial"),
            ),
        };
        let failure = ExecutionFailure::from_agent_error(&error);
        let wire = super::execution_failure_to_acp_error(&failure);
        assert_eq!(wire.code, ACP_TURN_EXECUTION_FAILED_CODE);
        assert_eq!(wire.message, error.user_facing_message());
        let data = wire.data.unwrap();
        assert_eq!(data["kind"], "llm");
        assert_eq!(data["diagnostic"], serde_json::json!(failure.diagnostic));
        assert_eq!(
            data["error_category"],
            serde_json::json!(failure.error_category)
        );
        assert_eq!(data["causes"], serde_json::json!(failure.causes));
    }

    /// fatal failure → 唯一 `Internal` 类别穷尽映射到命名 code `-32000`。
    #[test]
    fn execution_failure_kind_exhaustive_mapping_pins_named_code() {
        assert_eq!(
            crate::host::prompt::prompt_turn::execution_failure_kind_code(
                ExecutionFailureKind::Internal
            ),
            -32000
        );
        assert_eq!(
            crate::host::prompt::prompt_turn::execution_failure_kind_code(
                ExecutionFailureKind::Internal
            ),
            ACP_TURN_EXECUTION_FAILED_CODE,
            "Internal 必须使用具名常量（替代调用点 magic number）"
        );
        assert_eq!(
            crate::host::prompt::prompt_turn::execution_failure_kind_code(
                ExecutionFailureKind::Llm
            ),
            ACP_TURN_EXECUTION_FAILED_CODE
        );
        assert_eq!(
            crate::host::prompt::prompt_turn::execution_failure_kind_code(
                ExecutionFailureKind::LlmHttp
            ),
            ACP_TURN_EXECUTION_FAILED_CODE
        );
    }

    /// fatal → Err：code = -32000（具名常量）、message = failure 的脱敏
    /// public message、data = 稳定 allowlist 分类。
    #[test]
    fn fatal_failure_maps_to_server_error_with_code_message_data() {
        let failure = ExecutionFailure::internal("LLM API error");
        let err = super::execution_failure_to_acp_error(&failure);
        assert_eq!(err.code, ACP_TURN_EXECUTION_FAILED_CODE);
        assert_eq!(err.message, "LLM API error");
        assert_eq!(err.data, Some(serde_json::json!({"kind": "internal"})));
    }

    #[test]
    fn llm_http_failure_maps_status_and_original_to_wire() {
        let failure = ExecutionFailure::from_agent_error(&AgentError::LlmHttpError {
            status: 421,
            message: "Misdirected Request token=top-secret".to_string(),
        });
        let err = super::execution_failure_to_acp_error(&failure);

        assert_eq!(err.code, ACP_TURN_EXECUTION_FAILED_CODE);
        assert!(err.message.contains("LLM HTTP 421"));
        assert!(err.message.contains("Misdirected Request"));
        assert!(err.message.contains("top-secret"));
        let data = err.data.unwrap();
        assert_eq!(data["kind"], "llm_http");
        assert_eq!(data["status"], 421);
        assert_eq!(
            data["error_category"],
            serde_json::json!(failure.error_category)
        );
        assert_eq!(data["causes"], serde_json::json!(failure.causes));
    }

    #[test]
    fn llm_http_serialized_error_preserves_structured_details() {
        let failure = ExecutionFailure::from_agent_error(&AgentError::LlmHttpError {
            status: 401,
            message: r#"Unauthorized Authorization:'Bearer auth-secret' api_key="key-secret" endpoint="https://api.example.test/v1?token=query-secret""#.to_string(),
        });
        let err = super::execution_failure_to_acp_error(&failure);
        let wire = serde_json::to_value(&err).expect("AcpError 序列化不应失败");

        assert_eq!(wire["data"]["kind"], "llm_http");
        assert_eq!(wire["data"]["status"], 401);
        assert_eq!(
            wire["data"]["error_category"],
            serde_json::json!(failure.error_category)
        );
        assert_eq!(wire["data"]["causes"], serde_json::json!(failure.causes));
        assert!(wire["message"].as_str().unwrap().contains("Unauthorized"));
        for secret in ["auth-secret", "key-secret", "query-secret"] {
            assert!(wire["message"].as_str().unwrap().contains(secret));
        }
    }

    #[test]
    fn typed_model_failure_projects_complete_diagnostic() {
        let failure = ExecutionFailure::from_agent_error(&AgentError::ModelError(
            peri_model::ModelError::http_status(429, "anthropic", Some("req_429")),
        ));
        let err = super::execution_failure_to_acp_error(&failure);

        let data = err.data.as_ref().unwrap();
        assert_eq!(data["kind"], "llm_http");
        assert_eq!(data["status"], 429);
        assert_eq!(data["diagnostic"], serde_json::json!(failure.diagnostic));
        assert_eq!(
            data["error_category"],
            serde_json::json!(failure.error_category)
        );
        assert_eq!(data["causes"], serde_json::json!(failure.causes));
        let wire = serde_json::to_string(&err).expect("safe ACP error should serialize");
        assert!(data["diagnostic"]["body"].is_null());
        assert!(!wire.contains("prompt"));
    }

    #[test]
    fn typed_model_failure_preserves_credential_shaped_identity() {
        let credential = "sk-ant-api03-very-secret";
        let failure = ExecutionFailure::from_agent_error(&AgentError::ModelError(
            peri_model::ModelError::http_status(401, credential, Some(credential)),
        ));
        let err = super::execution_failure_to_acp_error(&failure);
        let wire = serde_json::to_string(&err).expect("safe ACP error should serialize");

        assert!(wire.contains(credential));
        assert!(wire.contains("provider"));
        assert!(wire.contains("request_id"));
    }

    #[test]
    fn non_http_failure_omits_status_even_for_inconsistent_input() {
        let failure = ExecutionFailure {
            kind: ExecutionFailureKind::Llm,
            public_message: "LLM failure".to_string(),
            error_category: None,
            causes: Vec::new(),
            http_status: Some(500),
            diagnostic: None,
        };

        let err = super::execution_failure_to_acp_error(&failure);
        assert_eq!(err.data, Some(serde_json::json!({"kind": "llm"})));
    }

    /// fatal 空 message → 非空稳定 fallback（脱敏、无内部细节）。
    #[test]
    fn fatal_failure_empty_message_falls_back_to_nonempty_safe_text() {
        let failure = ExecutionFailure::internal("");
        let err = super::execution_failure_to_acp_error(&failure);
        assert_eq!(err.code, ACP_TURN_EXECUTION_FAILED_CODE);
        assert_eq!(err.message, EXECUTION_FAILURE_FALLBACK_MESSAGE);
        assert!(!err.message.is_empty(), "fallback message 必须非空");
    }

    /// `prompt_wire_response`：fatal（即便 stop_reason=EndTurn）→ Err，且
    /// serialized 形态包含当前 allowlist `data` payload。
    #[test]
    fn prompt_wire_response_fatal_returns_error_with_allowlist_data() {
        let failure = ExecutionFailure::internal("middleware fatal");
        let err = crate::host::prompt::prompt_turn::prompt_wire_response(
            Some(&failure),
            crate::session::executor::PromptStopReason::EndTurn,
            0,
        )
        .expect_err("fatal failure 必须映射为 Err，不得返回成功 AttemptResult");
        assert_eq!(err.code, ACP_TURN_EXECUTION_FAILED_CODE);
        assert_eq!(err.message, "middleware fatal");
        assert_eq!(err.data, Some(serde_json::json!({"kind": "internal"})));

        let wire = serde_json::to_value(&err).expect("AcpError 序列化不应失败");
        assert_eq!(wire["code"], ACP_TURN_EXECUTION_FAILED_CODE);
        assert_eq!(wire["message"], "middleware fatal");
        assert_eq!(wire["data"], serde_json::json!({"kind": "internal"}));
    }

    /// 用户 cancel → 成功 `AttemptResult(Cancelled)`，不升级为请求错误。
    #[test]
    fn prompt_wire_response_cancel_is_success_prompt_response() {
        let value = crate::host::prompt::prompt_turn::prompt_wire_response(
            None,
            crate::session::executor::PromptStopReason::Cancelled,
            0,
        )
        .expect("cancel 必须返回成功 AttemptResult");
        assert_eq!(value["stopReason"], "cancelled", "{value}");
        assert!(value.get("error").is_none(), "成功响应不应携带 error 字段");
    }

    /// 最大轮数 → 成功 `AttemptResult(MaxTurnRequests)`。
    #[test]
    fn prompt_wire_response_max_turn_requests_is_success_prompt_response() {
        let value = crate::host::prompt::prompt_turn::prompt_wire_response(
            None,
            crate::session::executor::PromptStopReason::MaxTurnRequests,
            0,
        )
        .expect("max-iterations 必须返回成功 AttemptResult");
        assert_eq!(value["stopReason"], "max_turn_requests", "{value}");
        assert!(value.get("error").is_none());
    }

    #[test]
    fn prompt_wire_response_max_tokens_preserves_incomplete_stop_reason() {
        let value = crate::host::prompt::prompt_turn::prompt_wire_response(
            None,
            crate::session::executor::PromptStopReason::MaxTokens,
            0,
        )
        .expect("输出截断是标准停止状态，不是 JSON-RPC 错误");
        assert_eq!(value["stopReason"], "max_tokens");
        assert!(value.get("error").is_none());
    }

    /// 正常完成 → 成功 `AttemptResult(EndTurn)`。
    #[test]
    fn prompt_wire_response_end_turn_is_success_prompt_response() {
        let value = crate::host::prompt::prompt_turn::prompt_wire_response(
            None,
            crate::session::executor::PromptStopReason::EndTurn,
            0,
        )
        .expect("正常完成必须返回成功 AttemptResult");
        assert_eq!(value["stopReason"], "end_turn", "{value}");
        assert!(value.get("error").is_none());
    }

    /// System MCP 启动准入失败（`McpMiddleware`）在 ACP 边界的投影契约：
    /// 类别固定 `Internal` → `-32000`、`data` 不携带 status / diagnostic，
    /// 但保留 error_category / causes；message 保留
    /// `Middleware error: {middleware} - {reason}` 形态。
    ///
    /// 真实失败文本由 `host::mcp_v4_startup_tests` 的端到端用例断言（真实
    /// gate 产生的 `ExecutionFailure` 走同一投影函数）。
    #[test]
    fn system_mcp_middleware_error_projects_standard_acp_error() {
        let failure = ExecutionFailure::from_agent_error(&AgentError::MiddlewareError {
            middleware: "McpMiddleware".to_string(),
            reason: "System MCP startup rejected".to_string(),
        });
        assert_eq!(failure.kind, ExecutionFailureKind::Internal);
        assert_eq!(failure.http_status, None);
        assert!(failure.diagnostic.is_none(), "非模型失败不得携带模型诊断");

        let err = crate::host::prompt::prompt_turn::prompt_wire_response(
            Some(&failure),
            crate::session::executor::PromptStopReason::EndTurn,
            0,
        )
        .expect_err("启动准入失败必须映射为协议错误，不得返回成功 AttemptResult");
        assert_eq!(err.code, ACP_TURN_EXECUTION_FAILED_CODE);
        assert_eq!(
            err.message,
            "Middleware error: McpMiddleware - System MCP startup rejected"
        );
        assert_eq!(
            err.data,
            Some(serde_json::json!({
                "kind": "internal",
                "error_category": failure.error_category,
                "causes": failure.causes,
            }))
        );

        let wire = serde_json::to_value(&err).expect("AcpError 序列化不应失败");
        assert_eq!(wire["code"], ACP_TURN_EXECUTION_FAILED_CODE);
        assert_eq!(
            wire["data"],
            serde_json::json!({
                "kind": "internal",
                "error_category": failure.error_category,
                "causes": failure.causes,
            })
        );
    }
}

// [回归测试] §7.3 有界等待摘要：无未结算任务时响应保持原形；有则携带 pending:n。
#[test]
fn test_prompt_wire_response_carries_pending_tasks_only_when_unsettled() {
    let settled = crate::host::prompt::prompt_turn::prompt_wire_response(
        None,
        crate::session::executor::PromptStopReason::EndTurn,
        0,
    )
    .unwrap();
    assert!(
        settled.get("_meta").is_none_or(serde_json::Value::is_null),
        "无未结算任务不得附加 pending 标记: {settled}"
    );

    let pending = crate::host::prompt::prompt_turn::prompt_wire_response(
        None,
        crate::session::executor::PromptStopReason::EndTurn,
        3,
    )
    .unwrap();
    assert_eq!(pending["_meta"]["peri"]["pendingTasks"], 3, "{pending}");
    assert_eq!(pending["stopReason"], "end_turn", "{pending}");
}
