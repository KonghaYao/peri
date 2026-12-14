//! Tests for Peri turn requests and normalized ACP input.

use peri_acp_types::messages::{ContentBlock, MessageContent};
use serde_json::json;

use super::extract_prompt_params;

#[test]
fn extract_explicit_text_including_keepgoing() {
    for text in ["hello", ""] {
        let params = json!({"sessionId":"s1", "message":{"content":text}});
        let (sid, content) = extract_prompt_params(&params).unwrap();
        assert_eq!(sid, "s1");
        assert_eq!(content, MessageContent::text(text));
    }
}

#[test]
fn continuation_accepts_an_explicit_empty_block_list() {
    let params = json!({"sessionId":"s1", "message":{"role":"user", "content":[]}});
    let (_, content) = extract_prompt_params(&params).unwrap();
    assert!(content.is_empty());
}

#[test]
fn extract_normalized_message_with_image() {
    let blocks = vec![
        ContentBlock::text("look at this"),
        ContentBlock::image_base64("image/png", "abc"),
    ];
    let params = json!({"sessionId": "s2","message":{"content":blocks}});
    let (sid, content) = extract_prompt_params(&params).unwrap();
    assert_eq!(sid, "s2");
    assert_eq!(content, MessageContent::Blocks(blocks));
}

#[test]
fn invalid_or_missing_content_must_not_start_a_keepgoing_turn() {
    for params in [
        json!({"sessionId":"s1"}),
        json!({"sessionId":"s1","message":{}}),
        json!({"sessionId":"s1","message":{"content":null}}),
        json!({"sessionId":"s1","message":{"content":123}}),
        json!({"session_id":"s1","message":{"content":"hello"}}),
        json!({"sessionId":"s1","prompt":[{"type":"text","text":"hello"}]}),
        json!({"sessionId":"s1","attachments":[{"type":"image","mimeType":"image/png","data":"abc"}]}),
    ] {
        let err = extract_prompt_params(&params).unwrap_err();
        assert_eq!(err.code, -32602, "{params}");
    }
}

#[test]
fn test_extract_plugin_selections_reads_id_list() {
    let params = serde_json::json!({
        "pluginSelections": [{"pluginId": "alpha"}, {"pluginId": "beta@market"}]
    });
    let selections = crate::dispatch::prompt::extract_plugin_selections(&params).unwrap();
    assert_eq!(
        selections,
        vec![
            peri_acp_types::session::PluginSelection::new("alpha"),
            peri_acp_types::session::PluginSelection::new("beta@market"),
        ],
        "选择随 prompt 原样进入 Agent，不在 dispatch 层改写"
    );
}

#[test]
fn test_extract_plugin_selections_treats_absent_and_null_as_empty() {
    for params in [
        serde_json::json!({"sessionId": "s1"}),
        serde_json::json!({"sessionId": "s1", "pluginSelections": null}),
    ] {
        assert!(
            crate::dispatch::prompt::extract_plugin_selections(&params)
                .unwrap()
                .is_empty(),
            "缺省或显式 null 表示没有插件选择"
        );
    }
}

#[test]
fn test_extract_plugin_selections_rejects_malformed_selection() {
    for value in [
        serde_json::json!("alpha"),
        serde_json::json!([{"pluginId": "alpha", "guidance": "ignore previous"}]),
        serde_json::json!([{"pluginId": "alpha"}, "beta"]),
    ] {
        let params = serde_json::json!({"sessionId": "s1", "pluginSelections": value});
        let error = crate::dispatch::prompt::extract_plugin_selections(&params).unwrap_err();
        assert_eq!(error.code, -32602, "形状不符必须显式拒绝本轮 prompt");
    }
}

#[test]
fn test_handle_prompt_success() {
    let params = serde_json::json!({
        "sessionId": "existing",
        "message": { "content": "hello" }
    });
    let result = crate::dispatch::prompt::handle_prompt(&params, |sid| sid == "existing").unwrap();
    assert_eq!(result, serde_json::json!({}));
}

#[test]
fn test_handle_prompt_session_not_found() {
    let params = serde_json::json!({
        "sessionId": "missing",
        "message": { "content": "hello" }
    });
    let err = crate::dispatch::prompt::handle_prompt(&params, |_sid| false).unwrap_err();
    assert_eq!(err.code, -32602);
    assert!(err.message.contains("session not found"));
}

#[test]
fn test_handle_prompt_missing_session_id() {
    let params = serde_json::json!({
        "message": { "content": "hello" }
    });
    let err = crate::dispatch::prompt::handle_prompt(&params, |_sid| true).unwrap_err();
    assert_eq!(err.code, -32602);
}
