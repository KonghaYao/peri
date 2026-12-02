//! `/workspace` 路径规则与游标键规则的契约测试。

use crate::errors::ErrorCode;

use super::*;

fn path_error(path: &str) -> (ErrorCode, String) {
    let error = validate_workspace_path(path, true).unwrap_err();
    (error.code(), error.message().to_owned())
}

fn key_error(path: &str) -> (ErrorCode, String) {
    let error = validate_listing_key(path).unwrap_err();
    (error.code(), error.message().to_owned())
}

#[test]
fn workspace_root_and_nested_paths_are_valid() {
    assert_eq!(
        validate_workspace_path("/workspace", true).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        validate_workspace_path("/workspace/a.txt", true).unwrap(),
        vec!["a.txt".to_owned()]
    );
    assert_eq!(
        validate_workspace_path("/workspace/dir/sub/name.txt", true).unwrap(),
        vec!["dir".to_owned(), "sub".to_owned(), "name.txt".to_owned()]
    );
    // 隐藏文件不是保留段，只有 `.codex`/`.managed-agents*` 是。
    assert!(validate_workspace_path("/workspace/.git/config", true).is_ok());
    assert!(validate_workspace_path("/workspace/.codex2/x", true).is_ok());
    // 只有 `/workspace/outputs` 本身被禁止，其子路径仍可读写。
    assert!(validate_workspace_path("/workspace/outputs/x", true).is_ok());
    // 写入路径（allowRoot=false）不接受根。
    assert!(validate_workspace_path("/workspace", false).is_err());
}

#[test]
fn plain_path_rules_match_the_baseline() {
    let invalid = (
        ErrorCode::InvalidFilePath,
        "path must be a plain file path under /workspace.".to_owned(),
    );
    for path in [
        "",
        "/workspace/",
        "/workspace//a",
        "/workspace/a//b",
        "/workspace/a/",
        "/workspace/a/../b",
        "/workspace/./a",
        "/workspace/..",
        "/workspace/a\\b",
        "workspace/a",
        "/workspaces/a",
        "/workspace/outputs",
        "/Workspace/OUTPUTS",
        "/workspace/.codex",
        "/workspace/.Codex/state",
        "/workspace/.managed-agents",
        "/workspace/.MANAGED-AGENTS-1/x",
    ] {
        assert_eq!(path_error(path), invalid, "{path:?}");
    }

    let (code, message) = path_error("/workspace/a\0b");
    assert_eq!(code, ErrorCode::InvalidFilePath);
    assert_eq!(message, invalid.1);
}

#[test]
fn length_and_depth_limits_are_utf16_based() {
    // 4096 UTF-16 单位合法：😀 占 2，BMP 占 1。
    let prefix = "/workspace/";
    let bmp = "a".repeat(MAX_WORKSPACE_PATH_LENGTH - prefix.len());
    assert_eq!(
        utf16_len(&format!("{prefix}{bmp}")),
        MAX_WORKSPACE_PATH_LENGTH
    );
    assert!(validate_workspace_path(&format!("{prefix}{bmp}"), true).is_ok());
    let too_long = format!("{prefix}{bmp}a");
    assert_eq!(
        path_error(&too_long),
        (
            ErrorCode::InvalidFilePath,
            "path must be a plain file path under /workspace.".to_owned()
        )
    );

    // 补充平面字符按 2 个 UTF-16 单位计数，而 `str` 字节长度远超上限。
    let astral = format!(
        "{}{}",
        "😀".repeat((MAX_WORKSPACE_PATH_LENGTH - prefix.len() - 1) / 2),
        "a"
    );
    assert_eq!(
        utf16_len(&format!("{prefix}{astral}")),
        MAX_WORKSPACE_PATH_LENGTH
    );
    assert!(format!("{prefix}{astral}").len() > MAX_WORKSPACE_PATH_LENGTH);
    assert!(validate_workspace_path(&format!("{prefix}{astral}"), true).is_ok());

    let deepest = format!("{prefix}{}", vec!["a"; MAX_WORKSPACE_SEGMENTS].join("/"));
    assert!(validate_workspace_path(&deepest, true).is_ok());
    let deeper = format!("{deepest}/a");
    assert_eq!(
        path_error(&deeper),
        (
            ErrorCode::InvalidFilePath,
            "path must be a plain file path under /workspace.".to_owned()
        )
    );
}

#[test]
fn listing_keys_allow_reserved_names_but_keep_the_shape() {
    assert!(validate_listing_key("/workspace/.codex/state").is_ok());
    assert!(validate_listing_key("/workspace/outputs/file.txt").is_ok());
    assert_eq!(
        validate_listing_key("/workspace/a/b").unwrap(),
        vec!["a".to_owned(), "b".to_owned()]
    );

    let invalid = (
        ErrorCode::InvalidRequest,
        "page must be a cursor returned by a previous list.".to_owned(),
    );
    assert_eq!(key_error(""), invalid);
    assert_eq!(key_error("/workspace"), invalid);
    assert_eq!(key_error("/workspace/"), invalid);
    assert_eq!(key_error("/workspace/a//b"), invalid);
    assert_eq!(key_error("/workspace/a/../b"), invalid);
    assert_eq!(key_error("workspace/a"), invalid);
    let too_long = format!(
        "/workspace/{}",
        vec!["a"; MAX_WORKSPACE_SEGMENTS + 1].join("/")
    );
    assert_eq!(key_error(&too_long).0, ErrorCode::InvalidRequest);
    assert_eq!(key_error("/workspace/a\0b"), invalid);
    let oversized = format!("/workspace/{}", "a".repeat(33_000));
    assert_eq!(key_error(&oversized), invalid);
}

#[test]
fn temporary_names_are_the_fixed_write_shape_only() {
    assert!(is_temporary_name(".peri-0123456789abcdef01234567.tmp"));
    assert!(!is_temporary_name(".peri-0123456789abcdef0123456.tmp"));
    assert!(!is_temporary_name(".peri-0123456789ABCDEF01234567.tmp"));
    assert!(!is_temporary_name(".peri-notatemp.tmp"));
    assert!(!is_temporary_name("peri-0123456789abcdef01234567.tmp"));
    assert!(!is_temporary_name(".peri-0123456789abcdef01234567.txt"));
}

#[test]
fn logical_paths_round_trip_from_components() {
    assert_eq!(logical_path(&[]), "/workspace");
    assert_eq!(
        logical_path(&["dir".to_owned(), "a.txt".to_owned()]),
        "/workspace/dir/a.txt"
    );
}
