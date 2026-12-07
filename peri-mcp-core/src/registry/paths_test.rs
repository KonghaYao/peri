use super::paths::*;

#[test]
fn encodes_slash_and_plus_once_in_exact_path() {
    // 设计 §3.2：`org.example/search` + `1.2.0+build.3`
    let path = exact_version_path("org.example/search", "1.2.0+build.3");
    assert_eq!(
        path,
        "/v0.1/servers/org.example%2Fsearch/versions/1.2.0%2Bbuild.3"
    );
}

#[test]
fn list_search_and_versions_paths() {
    assert_eq!(
        list_servers_path(30),
        "/v0.1/servers?version=latest&limit=30"
    );
    assert_eq!(
        search_servers_path("filesystem", 30),
        "/v0.1/servers?version=latest&search=filesystem&limit=30"
    );
    assert_eq!(
        versions_path("org.example/search"),
        "/v0.1/servers/org.example%2Fsearch/versions"
    );
    assert_eq!(
        latest_version_path("org.example/search"),
        "/v0.1/servers/org.example%2Fsearch/versions/latest"
    );
}

#[test]
fn page_path_encodes_cursor_once() {
    let path = list_servers_page_path(None, 2, "ac.inference.sh/mcp:2.0.1");
    assert!(path.starts_with("/v0.1/servers?"));
    assert!(path.contains("version=latest"));
    assert!(path.contains("limit=2"));
    assert!(path.contains("cursor=ac.inference.sh%2Fmcp%3A2.0.1"));
}

#[test]
fn encode_path_segment_leaves_unreserved() {
    assert_eq!(encode_path_segment("abc.DEF-1_2~"), "abc.DEF-1_2~");
    assert_eq!(encode_path_segment("a/b"), "a%2Fb");
    assert_eq!(encode_path_segment("1+2"), "1%2B2");
}
