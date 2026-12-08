use super::*;
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/registry")
        .join(name)
}

fn load_list(name: &str) -> RegistryListResponse {
    let text = std::fs::read_to_string(fixture(name)).expect(name);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {name}: {e}"))
}

#[test]
fn parse_list_latest_limit5() {
    let list = load_list("list_latest_limit5.json");
    assert_eq!(list.servers.len(), 5);
    assert_eq!(list.metadata.count, Some(5));
    assert_eq!(
        list.metadata.next_cursor.as_deref(),
        Some("ac.tandem/docs-mcp:0.3.2")
    );
    assert_eq!(list.servers[0].server.name, "ac.compare/air-conditioners");
    let status = parse_lifecycle_status(list.servers[0].meta.as_ref());
    assert_eq!(status, RegistryLifecycleStatus::Active);
}

#[test]
fn parse_search_filesystem() {
    let list = load_list("search_filesystem.json");
    assert!(!list.servers.is_empty());
    assert!(list
        .servers
        .iter()
        .any(|s| s.server.name.contains("filesystem")));
    assert_eq!(list.metadata.count, Some(5));
    assert!(list.metadata.next_cursor.is_some());
}

#[test]
fn parse_page_fixtures() {
    let page1 = load_list("list_page1_limit2.json");
    assert_eq!(page1.servers.len(), 2);
    assert_eq!(page1.metadata.count, Some(2));
    assert_eq!(
        page1.metadata.next_cursor.as_deref(),
        Some("ac.inference.sh/mcp:2.0.1")
    );

    let page2 = load_list("list_page2_cursor.json");
    assert_eq!(page2.servers.len(), 2);
    assert_eq!(
        page2.metadata.next_cursor.as_deref(),
        Some("ac.snag/snag:1.0.0")
    );
}

#[test]
fn parse_versions_list() {
    let list = load_list("versions_npm.json");
    assert_eq!(list.servers.len(), 3);
    assert!(list
        .servers
        .iter()
        .all(|s| s.server.name == "com.pulsemcp/remote-filesystem"));
    let versions: Vec<_> = list
        .servers
        .iter()
        .map(|s| s.server.version.as_str())
        .collect();
    assert!(versions.contains(&"0.1.5"));
}

#[test]
fn parse_design_and_detail_shapes() {
    for name in [
        "design_npm_detail.json",
        "design_http_detail.json",
        "detail_npm.json",
        "detail_http.json",
        "detail_docs_mcp.json",
    ] {
        let text = std::fs::read_to_string(fixture(name)).expect(name);
        let detail: RegistryServerDetail =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {name}: {e}"));
        assert!(!detail.server.name.is_empty(), "{name}");
        assert!(!detail.server.version.is_empty(), "{name}");
    }
}

#[test]
fn malformed_list_fails_strict_parse() {
    let text = std::fs::read_to_string(fixture("malformed_list.json")).unwrap();
    let err = serde_json::from_str::<RegistryListResponse>(&text).unwrap_err();
    // 中间项缺少 server 字段 → 严格 DTO 失败。
    assert!(
        err.to_string().contains("server") || err.to_string().contains("missing"),
        "unexpected error: {err}"
    );
}
