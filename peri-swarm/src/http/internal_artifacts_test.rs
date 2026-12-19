//! Small unit checks for the internal MCP bearer parser and path validator.

use super::*;
use crate::domain::ErrorCode;

#[test]
fn bearer_token_requires_exactly_one_well_formed_header() {
    let mut headers = HeaderMap::new();
    assert!(bearer_token(&headers).is_none());
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_static("Bearer abc.def.ghi"),
    );
    assert_eq!(bearer_token(&headers), Some("abc.def.ghi"));
    headers.append(AUTHORIZATION, HeaderValue::from_static("Bearer second"));
    assert!(bearer_token(&headers).is_none());

    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Basic abc"));
    assert!(bearer_token(&headers).is_none());

    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer a b"));
    assert!(bearer_token(&headers).is_none());
}

#[test]
fn relative_paths_reject_escapes_and_control_characters() {
    assert_eq!(
        validate_relative_path("dir/file.txt").expect("valid"),
        vec!["dir", "file.txt"]
    );
    let too_long = "a".repeat(MAX_PATH_BYTES + 1);
    for path in [
        "",
        "/abs/file",
        "dir\\file",
        "dir//file",
        "./file",
        "dir/./file",
        "..",
        "dir/../file",
        "file\u{0}name",
        "line\nbreak",
        too_long.as_str(),
    ] {
        let error = validate_relative_path(path).expect_err(path);
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{path:?}");
    }
}
