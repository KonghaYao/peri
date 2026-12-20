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

#[cfg(unix)]
#[test]
fn workspace_read_keeps_the_verified_file_after_directory_replacement() {
    use std::io::Read;
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().to_str().unwrap();
    let dir = root.path().join("sub");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("file"), b"original").unwrap();
    let mut file = open_workspace_file(cwd, "sub/file").unwrap();
    std::fs::rename(&dir, root.path().join("old")).unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("file"), b"other").unwrap();
    symlink(other.path(), &dir).unwrap();
    let mut data = Vec::new();
    file.read_to_end(&mut data).unwrap();
    assert_eq!(data, b"original");
    assert!(open_workspace_file(cwd, "sub/file").is_err());
    assert!(open_workspace_file(cwd, "old").is_err());
}
