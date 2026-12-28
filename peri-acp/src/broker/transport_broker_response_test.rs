//! ACP v2 表单、审批和答复契约。

use super::{
    sample_questions, ApprovalDecision, InteractionFailure, InteractionResponse, SessionId,
    UnansweredCause,
};
use agent_client_protocol_schema::v2::RequestPermissionResponse;
use serde_json::json;

// ─── build_elicitation_params：schema 构造 ───

#[test]
fn test_build_elicitation_params_single_select_form() {
    let params = crate::broker::transport_broker::build_elicitation_params(
        &sample_questions(),
        SessionId::new("s1"),
    );

    // 顶层协议形状：mode=form + sessionId scope + message
    assert_eq!(params["mode"], "form");
    assert_eq!(params["sessionId"], "s1");
    assert_eq!(
        params["message"],
        "Please provide the requested information"
    );

    // 单选：type=string + oneOf（const/title）+ title/description
    let choice = &params["requestedSchema"]["properties"]["choice"];
    assert_eq!(choice["type"], "string");
    assert_eq!(choice["title"], "部署环境");
    assert_eq!(choice["description"], "选择部署环境？");
    assert_eq!(choice["oneOf"][0]["const"], "生产");
    assert_eq!(choice["oneOf"][0]["title"], "生产");
    assert_eq!(choice["oneOf"][0]["description"], "生产环境");
    assert_eq!(choice["oneOf"][1]["const"], "测试");
}

#[test]
fn test_build_elicitation_params_multi_select_and_free_text() {
    let params = crate::broker::transport_broker::build_elicitation_params(
        &sample_questions(),
        SessionId::new("s1"),
    );
    let props = &params["requestedSchema"]["properties"];

    // 多选：type=array + items.anyOf，option description 注入 items 层
    let multi = &props["multi"];
    assert_eq!(multi["type"], "array");
    assert_eq!(multi["title"], "功能");
    assert_eq!(multi["items"]["anyOf"][0]["const"], "a");
    assert_eq!(multi["items"]["anyOf"][0]["description"], "desc-a");
    assert!(multi["items"]["anyOf"][1].get("description").is_none());

    // 自由文本：type=string，无 oneOf/anyOf
    let text = &props["text"];
    assert_eq!(text["type"], "string");
    assert_eq!(text["title"], "补充");
    assert_eq!(text["description"], "补充说明？");
    assert!(text.get("oneOf").is_none());
}

#[test]
fn test_build_elicitation_params_empty_questions() {
    let params =
        crate::broker::transport_broker::build_elicitation_params(&[], SessionId::new("s1"));
    assert_eq!(params["mode"], "form");
    assert_eq!(params["sessionId"], "s1");
    assert_eq!(
        params["requestedSchema"]["properties"],
        json!({}),
        "空问题集 → 空 schema"
    );
}

// ─── parse_elicitation_response：accept ───

#[test]
fn test_parse_accept_maps_text_and_selected() {
    let response = crate::broker::transport_broker::parse_elicitation_response(
        json!({
            "action": "accept",
            "content": {
                "choice": "生产",
                "multi": ["a", "b"],
                "text": "自由补充",
            }
        }),
        sample_questions(),
    );

    let InteractionResponse::Answers(answers) = response else {
        panic!("accept 应返回 Answers: {response:?}");
    };
    assert_eq!(answers.len(), 3);
    // 单选 → text；多选 → selected；自由文本 → text
    assert_eq!(answers[0].id, "choice");
    assert_eq!(answers[0].text.as_deref(), Some("生产"));
    assert!(answers[0].selected.is_empty());
    assert_eq!(answers[1].id, "multi");
    assert_eq!(answers[1].selected, vec!["a", "b"]);
    assert!(answers[1].text.is_none());
    assert_eq!(answers[2].id, "text");
    assert_eq!(answers[2].text.as_deref(), Some("自由补充"));
}

#[test]
fn test_parse_accept_boolean_and_integer_to_text() {
    // map_elicitation_answer 的 Boolean/Integer 分支 → text（字符串化）。
    let response = crate::broker::transport_broker::parse_elicitation_response(
        json!({
            "action": "accept",
            "content": { "choice": true, "text": 42 }
        }),
        sample_questions(),
    );
    let InteractionResponse::Answers(answers) = response else {
        panic!("accept 应返回 Answers: {response:?}");
    };
    assert_eq!(answers[0].text.as_deref(), Some("true"));
    assert_eq!(answers[2].text.as_deref(), Some("42"));
}

#[test]
fn test_parse_accept_missing_content_keeps_none() {
    // content 缺失/缺 q_id → text=None（不兜底空串；空串只来自真实的空提交）。
    let response = crate::broker::transport_broker::parse_elicitation_response(
        json!({ "action": "accept" }),
        sample_questions(),
    );
    let InteractionResponse::Answers(answers) = response else {
        panic!("accept 应返回 Answers: {response:?}");
    };
    for a in &answers {
        assert!(a.text.is_none(), "缺 content → text=None: {a:?}");
        assert!(a.selected.is_empty());
    }
}

#[test]
fn test_parse_accept_empty_submission_is_valid_empty_answer() {
    // 用户真的提交了空内容：accept 仍是合法答案，保持空语义，不得升级为失败。
    let response = crate::broker::transport_broker::parse_elicitation_response(
        json!({
            "action": "accept",
            "content": { "choice": "", "multi": [], "text": "" }
        }),
        sample_questions(),
    );
    let InteractionResponse::Answers(answers) = response else {
        panic!("真实空提交必须保持 Answers: {response:?}");
    };
    assert_eq!(answers.len(), 3);
    assert_eq!(answers[0].text.as_deref(), Some(""));
    assert!(answers[1].selected.is_empty());
    assert_eq!(answers[2].text.as_deref(), Some(""));
}

// ─── parse_elicitation_response：decline / cancel / 兜底 ───

#[test]
fn test_parse_decline_rejected() {
    let response = crate::broker::transport_broker::parse_elicitation_response(
        json!({ "action": "decline" }),
        sample_questions(),
    );
    assert!(
        matches!(response, InteractionResponse::Rejected),
        "decline 应返回 Rejected: {response:?}"
    );
}

/// [回归测试] 裸 `cancel`（无 `_meta`：TUI Esc、owner 失效 / _peri/attempt
/// 取消等生命周期结算）是用户明确撤销提问 ⇒ 必须产出 `Rejected`。旧行为回落
/// 空 `Answers`，让模型把「取消」误读成「用户提交了空答案」。
#[test]
fn test_parse_bare_cancel_is_rejected() {
    let response = crate::broker::transport_broker::parse_elicitation_response(
        json!({ "action": "cancel" }),
        sample_questions(),
    );
    assert!(
        matches!(response, InteractionResponse::Rejected),
        "裸 cancel 必须是明确拒绝，不得回落空 Answers: {response:?}"
    );
}

/// [回归测试] 非交互客户端（`-p`）的 cancel 用 wire 字面键值声明了原因时，必须
/// 产出 `Unanswered` —— 若落回空 `Answers`（或降级成 `Rejected`），工具会把
/// 「无人可作答」说成用户回答或用户拒绝。参数化覆盖字面 wire 键/值、未知取值与
/// 取值形态畸形的声明：三种都表示「已声明无人可作答」，都必须产出 `Unanswered`。
#[test]
fn test_parse_cancel_with_unanswered_cause() {
    for (label, cause_value) in [
        ("字面 wire 键/值", json!("non_interactive_client")),
        ("更新的客户端", json!("some_future_client")),
        ("取值畸形", json!({"nested": "object"})),
    ] {
        for wire in [
            json!({ "action": "cancel", "_meta": { "peri.elicitationUnanswered": cause_value } }),
            json!({ "action": "cancel", "_meta": { "peri.elicitationUnanswered": cause_value, "other": 1 } }),
        ] {
            let response = crate::broker::transport_broker::parse_elicitation_response(
                wire.clone(),
                sample_questions(),
            );
            assert!(
                matches!(response, InteractionResponse::Unanswered { .. }),
                "{label} 的 cancel 必须产出 Unanswered: {wire} → {response:?}"
            );
        }
    }
}

/// 已知取值只映射到已知原因；无法识别的取值收敛成封闭的 `Unknown`，不把客户端
/// 自由文本原样转述给模型。
#[test]
fn test_parse_cancel_unanswered_cause_values() {
    let known = crate::broker::transport_broker::parse_elicitation_response(
        json!({
            "action": "cancel",
            "_meta": { "peri.elicitationUnanswered": "non_interactive_client" }
        }),
        sample_questions(),
    );
    assert!(
        matches!(
            known,
            InteractionResponse::Unanswered {
                cause: UnansweredCause::NonInteractiveClient
            }
        ),
        "wire 字面值 non_interactive_client 必须映射到已知原因: {known:?}"
    );

    let unknown = crate::broker::transport_broker::parse_elicitation_response(
        json!({
            "action": "cancel",
            "_meta": { "peri.elicitationUnanswered": "no_free_text_ever" }
        }),
        sample_questions(),
    );
    let InteractionResponse::Unanswered { cause } = unknown else {
        panic!("无法识别的取值仍必须产出 Unanswered: {unknown:?}");
    };
    assert_eq!(
        cause,
        UnansweredCause::Unknown,
        "无法识别的取值必须收敛为 Unknown: {cause:?}"
    );
    assert!(
        !cause.reason_text().contains("no_free_text_ever"),
        "不得转述客户端自由文本: {}",
        cause.reason_text()
    );
}

/// 缺声明、decline、accept、其它 `_meta` 键与 parse 失败都不得被误判成
/// 「无人可作答」：只有显式声明（`peri.elicitationUnanswered` 键存在）才算。
#[test]
fn test_parse_does_not_infer_unanswered_without_declaration() {
    let cases = [
        (
            "无 _meta 的 cancel（旧客户端/生命周期结算）",
            json!({ "action": "cancel" }),
        ),
        (
            "带无关 _meta 的 cancel",
            json!({ "action": "cancel", "_meta": { "peri.other": true } }),
        ),
        ("decline 不是无人可作答", json!({ "action": "decline" })),
        (
            "decline 带声明也不覆盖拒绝语义",
            json!({ "action": "decline", "_meta": { "peri.elicitationUnanswered": "non_interactive_client" } }),
        ),
        (
            "accept 不是无人可作答",
            json!({ "action": "accept", "content": { "choice": "生产" } }),
        ),
        ("未知 action", json!({ "action": "some_future_action" })),
        ("响应体畸形", json!({ "action": 7 })),
    ];
    for (label, wire) in cases {
        let response = crate::broker::transport_broker::parse_elicitation_response(
            wire.clone(),
            sample_questions(),
        );
        assert!(
            !matches!(response, InteractionResponse::Unanswered { .. }),
            "{label} 不得产出 Unanswered: {wire} → {response:?}"
        );
    }
}

/// [回归测试] 只有声明 `peri.elicitationUnanswered` 的 cancel 才是
/// `Unanswered`；无该声明的 cancel（含带无关 `_meta` 键）一律是明确拒绝
/// （`Rejected`），既不是「无人可作答」也不是空 `Answers`。
#[test]
fn test_parse_cancel_without_declaration_is_rejected() {
    for wire in [
        json!({ "action": "cancel", "_meta": { "peri.other": true } }),
        json!({ "action": "cancel", "_meta": {} }),
    ] {
        let response = crate::broker::transport_broker::parse_elicitation_response(
            wire.clone(),
            sample_questions(),
        );
        assert!(
            matches!(response, InteractionResponse::Rejected),
            "无声明 cancel 必须是 Rejected: {wire} → {response:?}"
        );
    }
}

#[test]
fn test_parse_permission_cancelled_maps_to_cancel_reject() {
    let response: RequestPermissionResponse = serde_json::from_value(json!({
        "outcome": { "outcome": "cancelled" }
    }))
    .unwrap();
    let decision = crate::broker::transport_broker::map_permission_response(response);
    let ApprovalDecision::Reject { reason, source } = decision else {
        panic!("cancelled permission 应映射为 Reject")
    };
    assert!(reason.contains("Cancelled by user"));
    assert_eq!(source, None);
}

#[test]
fn test_parse_unknown_action_returns_protocol_failure() {
    // 未知 action（Other 变体）是协议错误，不是用户提交空答案。
    let response = crate::broker::transport_broker::parse_elicitation_response(
        json!({ "action": "mystery" }),
        sample_questions(),
    );
    let InteractionResponse::Failed { failure } = response else {
        panic!("未知 action 必须显式失败: {response:?}");
    };
    let InteractionFailure::Transport { detail } = failure else {
        panic!("未知 action 属传输/协议失败: {failure:?}");
    };
    assert!(
        detail.contains("unsupported elicitation action"),
        "失败细节必须说明协议错误: {detail}"
    );
}

#[test]
fn test_parse_invalid_response_returns_protocol_failure() {
    // 响应解析失败是协议错误 → 显式失败（不 panic、不伪造空答案）。
    let response = crate::broker::transport_broker::parse_elicitation_response(
        json!({ "not": "a response" }),
        sample_questions(),
    );
    let InteractionResponse::Failed { failure } = response else {
        panic!("解析失败必须显式失败: {response:?}");
    };
    let InteractionFailure::Transport { detail } = failure else {
        panic!("解析失败属传输/协议失败: {failure:?}");
    };
    assert!(
        detail.contains("invalid elicitation response"),
        "失败细节必须说明协议错误: {detail}"
    );
}

#[test]
fn unoffered_permission_option_does_not_authorize_a_tool() {
    let response = serde_json::from_value(json!({
        "outcome": { "outcome": "selected", "optionId": "allow_always" }
    }))
    .unwrap();
    assert!(matches!(
        crate::broker::transport_broker::map_permission_response(response),
        ApprovalDecision::Reject { .. }
    ));
}
