//! Metrics, environment files and immutable session attributes.
use serde_json::{json, Value};

use crate::domain::{ArtifactsWindow, ErrorCode, ErrorKind, ItemOrder};

fn field(error: &crate::domain::SwarmError) -> String {
    error.details()["field"]
        .as_str()
        .expect("field path")
        .to_owned()
}

fn metrics_query(value: serde_json::Value) -> super::MetricsQuery {
    serde_json::from_value(value).expect("metrics query")
}

#[test]
fn the_metrics_window_defaults_to_one_day_and_is_bounded() {
    const DAY_US: i64 = 24 * 60 * 60 * 1_000_000;
    let now = 1_700_000_000_000_000;
    let window = super::resolve_metrics_window(&metrics_query(json!({})), now).expect("default");
    assert_eq!(window.end_time, now);
    assert_eq!(window.start_time, now - DAY_US);
    assert_eq!(window.limit, super::MetricsWindow::DEFAULT_LIMIT);

    let explicit = super::resolve_metrics_window(
        &metrics_query(json!({ "start_time": 10, "end_time": 20, "limit": 3 })),
        now,
    )
    .expect("explicit");
    assert_eq!((explicit.start_time, explicit.end_time), (10, 20));
    assert_eq!(explicit.limit, 3);

    let inverted = super::resolve_metrics_window(
        &metrics_query(json!({ "start_time": 21, "end_time": 20 })),
        now,
    )
    .expect_err("start after end");
    assert_eq!(field(&inverted), "start_time");

    let too_wide = super::resolve_metrics_window(
        &metrics_query(json!({
            "start_time": 0,
            "end_time": super::MetricsWindow::MAX_WINDOW_US + 1,
        })),
        now,
    )
    .expect_err("window above the cap");
    assert_eq!(field(&too_wide), "start_time");

    for limit in [0, super::MetricsWindow::MAX_LIMIT + 1] {
        let error = super::resolve_metrics_window(&metrics_query(json!({ "limit": limit })), now)
            .expect_err("limit outside the bound");
        assert_eq!(field(&error), "limit", "{limit}");
    }
}

#[test]
fn the_metrics_window_accepts_the_exact_cap() {
    let window = super::resolve_metrics_window(
        &metrics_query(json!({
            "start_time": 0,
            "end_time": super::MetricsWindow::MAX_WINDOW_US,
            "limit": super::MetricsWindow::MAX_LIMIT,
        })),
        1_700_000_000_000_000,
    )
    .expect("the documented maximum is accepted");
    assert_eq!(window.limit, super::MetricsWindow::MAX_LIMIT);
}

// ── environments.files ──────────────────────────────────────────────────────

fn file_body(value: serde_json::Value) -> super::EnvironmentFileCreateBody {
    serde_json::from_value(value).expect("environment file body")
}

fn files_query(value: serde_json::Value) -> super::EnvironmentFilesQuery {
    serde_json::from_value(value).expect("environment files query")
}

fn update_body(value: serde_json::Value) -> super::UpdateSessionBody {
    serde_json::from_value(value).expect("update body")
}

#[test]
fn an_inline_file_is_accepted_and_keeps_the_caller_path_and_data() {
    let request = super::resolve_environment_file_create(file_body(json!({
        "type": "inline",
        "path": "/workspace/notes/a.txt",
        "data": "aGVsbG8=",
    })))
    .expect("inline file");
    assert_eq!(request.path, "/workspace/notes/a.txt");
    assert_eq!(request.data, "aGVsbG8=", "桥的线协议要 base64 原文");
}

#[test]
fn a_file_id_variant_is_a_422_that_names_the_type_field() {
    let error = super::resolve_environment_file_create(file_body(json!({
        "type": "file_id",
        "file_id": "file_1",
        "path": "/workspace/notes/a.txt",
    })))
    .expect_err("file_id is a stated contract gap");
    assert_eq!(error.kind(), ErrorKind::Unprocessable);
    assert_eq!(error.code(), ErrorCode::UnsupportedContract);
    assert_eq!(field(&error), "type");
    assert_eq!(error.details()["resource"], json!("environments.files"));
    assert_eq!(error.details()["reason"], json!("files_api_unavailable"));
    assert_eq!(error.details()["supported"], json!(["inline"]));
}

#[test]
fn the_official_workspace_path_matrix_is_rejected_on_create() {
    for path in [
        "/workspace",
        "/workspace/../etc/passwd",
        "/workspace/a//b",
        "/workspace/a/./b",
        "/workspace/a\\b",
        "/workspace/a\0b",
        "/etc/passwd",
        "workspace/a",
        "/workspace/.codex/x",
        "/workspace/.managed-agents/x",
        "/workspace/.managed-agents-1/x",
        "/workspace/outputs",
        // 保留目录按 ASCII 大小写不敏感比较：大小写不敏感的 APFS 上
        // `.Codex` 与 `.codex` 是同一物理目录。
        "/workspace/.Codex/x",
        "/workspace/.MANAGED-AGENTS/x",
        "/workspace/.Managed-Agents-1/x",
        "/workspace/Outputs",
        "/workspace/",
    ] {
        let error = super::resolve_environment_file_create(file_body(json!({
            "type": "inline",
            "path": path,
            "data": "",
        })))
        .expect_err(path);
        assert_eq!(error.code(), ErrorCode::InvalidRequest, "{path}");
        assert_eq!(field(&error), "path", "{path}");
    }

    // 合法边界：`/workspace/outputs` 只有整串被保留，子路径可写；大小写变体
    // 只在保留目录的折叠比较下命中，普通目录不受影响。
    for path in [
        "/workspace/a",
        "/workspace/a/b.txt",
        "/workspace/outputs/x",
        "/workspace/Codex/x",
        "/workspace/Outputs/x",
        "/workspace/a/CODEX",
    ] {
        super::resolve_environment_file_create(file_body(json!({
            "type": "inline",
            "path": path,
            "data": "",
        })))
        .unwrap_or_else(|error| panic!("{path}: {error:?}"));
    }
}

#[test]
fn over_long_or_over_deep_paths_are_rejected() {
    let long_component = format!("/workspace/{}", "a".repeat(4090));
    let deep = format!("/workspace/{}", vec!["a"; 129].join("/"));
    for path in [long_component, deep] {
        let error = super::resolve_environment_file_create(file_body(json!({
            "type": "inline",
            "path": path,
            "data": "",
        })))
        .expect_err("bounded path");
        assert_eq!(field(&error), "path");
    }
}

#[test]
fn inline_data_must_be_canonical_standard_base64() {
    for data in ["!!!!", "aGVsbG8", "aGVs bG8=", "aGVsbG8\u{000b}"] {
        let error = super::resolve_environment_file_create(file_body(json!({
            "type": "inline",
            "path": "/workspace/a.txt",
            "data": data,
        })))
        .expect_err(data);
        assert_eq!(error.kind(), ErrorKind::BadRequest, "{data}");
        assert_eq!(field(&error), "data", "{data}");
        assert_eq!(error.details()["reason"], json!("invalid_base64"), "{data}");
    }
}

#[test]
fn inline_data_above_four_mebibytes_is_a_413() {
    use base64::Engine as _;
    let oversized = base64::engine::general_purpose::STANDARD.encode(vec![
        0u8;
        crate::domain::MAX_ENVIRONMENT_FILE_BYTES
            + 1
    ]);
    let error = super::resolve_environment_file_create(file_body(json!({
        "type": "inline",
        "path": "/workspace/big.bin",
        "data": oversized,
    })))
    .expect_err("decoded size above the gateway limit");
    assert_eq!(error.kind(), ErrorKind::PayloadTooLarge);
    assert_eq!(error.code(), ErrorCode::RequestTooLarge);
    assert_eq!(field(&error), "data");
}

#[test]
fn the_files_window_defaults_to_desc_twenty_and_passes_the_cursor_through() {
    let default =
        super::resolve_environment_files_window(&files_query(json!({}))).expect("default window");
    assert_eq!(default.order, ItemOrder::Desc);
    assert_eq!(default.limit, super::EnvironmentFilesWindow::DEFAULT_LIMIT);
    assert_eq!(default.path, None);
    assert_eq!(default.page, None);

    let explicit = super::resolve_environment_files_window(&files_query(json!({
        "limit": "5",
        "order": "asc",
        "path": "/workspace/notes",
        "page": "cGFnZS0y",
    })))
    .expect("explicit window");
    assert_eq!(explicit.order, ItemOrder::Asc);
    assert_eq!(explicit.limit, 5);
    assert_eq!(explicit.path.as_deref(), Some("/workspace/notes"));
    assert_eq!(
        explicit.page.as_deref(),
        Some("cGFnZS0y"),
        "page 是不透明游标，网关不解析"
    );

    let root = super::resolve_environment_files_window(&files_query(json!({
        "path": "/workspace",
    })))
    .expect("the workspace root is a valid list filter");
    assert_eq!(root.path.as_deref(), Some("/workspace"));
}

#[test]
fn the_files_window_rejects_out_of_range_and_unknown_values() {
    for limit in ["0", "101", "many"] {
        let error = super::resolve_environment_files_window(&files_query(json!({
            "limit": limit,
        })))
        .expect_err(limit);
        assert_eq!(error.code(), ErrorCode::InvalidQuery, "{limit}");
        assert_eq!(field(&error), "limit", "{limit}");
    }
    for (query, expected) in [
        (json!({ "order": "sideways" }), "order"),
        (json!({ "path": "/etc" }), "path"),
        (json!({ "path": "/workspace/a/../b" }), "path"),
        (json!({ "after": "x" }), "after"),
    ] {
        let error = super::resolve_environment_files_window(&files_query(query.clone()))
            .expect_err("invalid query");
        if expected == "path" {
            // 路径不是查询语法错误，而是请求值不合法：`400 invalid_request`，
            // `details.field` 指向路径本身（与桥的 `invalid_file_path` 一致）。
            assert_eq!(error.code(), ErrorCode::InvalidRequest, "{query}");
            assert_eq!(field(&error), expected, "{query}");
        } else {
            assert_eq!(error.code(), ErrorCode::InvalidQuery, "{query}");
            let details = error.details();
            assert!(
                details["field"] == json!(expected) || details["received"] == json!("sideways"),
                "{query}: {details}"
            );
        }
    }
}

#[test]
fn an_unknown_file_create_field_is_still_an_unknown_field() {
    let error = serde_json::from_value::<super::EnvironmentFileCreateBody>(json!({
        "type": "inline",
        "path": "/workspace/a",
        "data": "",
        "extra": true,
    }))
    .expect_err("deny_unknown_fields");
    assert!(error.to_string().contains("unknown field"), "{error}");
}

// ── agent.instructions is frozen at create ──────────────────────────────────

#[test]
fn instructions_updates_are_a_422_for_every_shape() {
    for value in [json!("be terse"), Value::Null, json!({"text": "x"})] {
        let error = super::resolve_update(update_body(json!({
            "agent": { "instructions": value },
        })))
        .expect_err("instructions are frozen at session create");
        assert_eq!(error.kind(), ErrorKind::Unprocessable, "{value}");
        assert_eq!(error.code(), ErrorCode::UnsupportedContract, "{value}");
        assert_eq!(field(&error), "agent.instructions", "{value}");
        assert_eq!(
            error.details()["reason"],
            json!("frozen_at_session_create"),
            "{value}"
        );
    }
}

#[test]
fn a_model_update_is_not_collateral_to_the_instructions_rule() {
    let command = super::resolve_update(update_body(json!({
        "agent": { "model": "model-b" },
    })))
    .expect("model update");
    assert_eq!(command.model.as_deref(), Some("model-b"));
}

#[test]
fn unknown_agent_fields_still_fail_serde_with_unknown_field() {
    let error = serde_json::from_value::<super::UpdateSessionBody>(json!({
        "agent": { "model": "model-b", "extra": true },
    }))
    .expect_err("deny_unknown_fields");
    assert!(error.to_string().contains("unknown field"), "{error}");
}

// ── session artifact list window ────────────────────────────────────────────

fn artifacts_query(pairs: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn artifact_list_window_defaults_to_twenty_desc_and_bounds_every_field() {
    let window = super::resolve_artifacts_window(&artifacts_query(&[])).expect("default");
    assert_eq!(window.limit, ArtifactsWindow::DEFAULT_LIMIT);
    assert_eq!(window.limit, 20);
    assert_eq!(window.order, ItemOrder::Desc);
    assert_eq!(window.after, None);
    assert_eq!(window.environment_id, None);

    let explicit = super::resolve_artifacts_window(&artifacts_query(&[
        ("limit", "100"),
        ("order", "asc"),
        ("after", "art_1"),
        ("environment_id", "env-1"),
    ]))
    .expect("explicit window");
    assert_eq!(explicit.limit, ArtifactsWindow::MAX_LIMIT);
    assert_eq!(explicit.order, ItemOrder::Asc);
    assert_eq!(explicit.after.as_deref(), Some("art_1"));
    assert_eq!(explicit.environment_id.as_deref(), Some("env-1"));

    let empty_environment =
        super::resolve_artifacts_window(&artifacts_query(&[("environment_id", "")]))
            .expect("an empty environment id is a valid filter");
    assert_eq!(empty_environment.environment_id.as_deref(), Some(""));

    for (pairs, expected_field) in [
        (vec![("limit", "0")], Some("limit")),
        (vec![("limit", "101")], Some("limit")),
        (vec![("limit", "abc")], Some("limit")),
        (vec![("order", "sideways")], None),
        (vec![("metadata[k]", "v")], Some("metadata[k]")),
        (vec![("after", "bad\nid")], Some("after")),
        (vec![("environment_id", "bad\nid")], Some("environment_id")),
    ] {
        let error = super::resolve_artifacts_window(&artifacts_query(&pairs))
            .expect_err("invalid artifact window");
        assert_eq!(error.kind(), ErrorKind::BadRequest, "{pairs:?}");
        assert_eq!(error.code(), ErrorCode::InvalidQuery, "{pairs:?}");
        match expected_field {
            Some(expected) => assert_eq!(field(&error), expected, "{pairs:?}"),
            None => assert_eq!(error.details()["received"], json!("sideways")),
        }
    }
}
