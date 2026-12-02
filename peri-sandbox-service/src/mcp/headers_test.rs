use axum::http::{header, HeaderMap, HeaderValue};

use super::*;

fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(*name, HeaderValue::from_static(value));
    }
    map
}

#[test]
fn strips_outer_credentials_and_hop_by_hop_headers() {
    let outer = headers(&[
        ("authorization", "Bearer outer"),
        ("connection", "keep-alive"),
        ("content-length", "12"),
        ("cookie", "a=b"),
        ("host", "swarm.example:8081"),
        ("keep-alive", "timeout=5"),
        ("origin", "https://evil.example"),
        ("proxy-authorization", "Basic x"),
        ("proxy-authenticate", "Basic"),
        ("te", "trailers"),
        ("trailer", "x"),
        ("transfer-encoding", "chunked"),
        ("upgrade", "h2c"),
        ("x-peri-sandbox-token", "outer"),
        ("x-peri-swarm-token", "outer"),
        ("x-peri-custom-token", "outer"),
        ("x-rivet-token", "outer"),
    ]);
    let forwarded = forward_headers(&outer, "inner-secret");
    for (name, _) in outer.iter() {
        // authorization/host 被替换为内层凭据与合法 Host，下面单独断言。
        if name == header::AUTHORIZATION || name == header::HOST {
            continue;
        }
        assert!(
            !forwarded.contains_key(name),
            "{name} 必须被剥离，实际仍在转发头中"
        );
    }
    assert_eq!(
        forwarded.get(header::AUTHORIZATION).unwrap(),
        "Bearer inner-secret"
    );
    assert_eq!(forwarded.get(header::HOST).unwrap(), "localhost");
}

#[test]
fn keeps_mcp_headers_and_content_negotiation_unchanged() {
    let outer = headers(&[
        ("mcp-session-id", "session-1"),
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-custom", "keep"),
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("last-event-id", "41"),
    ]);
    let forwarded = forward_headers(&outer, "inner-secret");
    assert_eq!(forwarded.get("mcp-session-id").unwrap(), "session-1");
    assert_eq!(forwarded.get("mcp-protocol-version").unwrap(), "2026-07-28");
    assert_eq!(forwarded.get("mcp-custom").unwrap(), "keep");
    assert_eq!(
        forwarded.get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );
    assert_eq!(
        forwarded.get(header::ACCEPT).unwrap(),
        "application/json, text/event-stream"
    );
    assert_eq!(forwarded.get("last-event-id").unwrap(), "41");
}

#[test]
fn never_reuses_outer_authorization() {
    let outer = headers(&[("authorization", "Bearer outer")]);
    let first = forward_headers(&outer, "token-a");
    let second = forward_headers(&outer, "token-b");
    assert_eq!(first.get(header::AUTHORIZATION).unwrap(), "Bearer token-a");
    assert_eq!(second.get(header::AUTHORIZATION).unwrap(), "Bearer token-b");
}

#[test]
fn does_not_invent_mcp_headers() {
    let forwarded = forward_headers(&HeaderMap::new(), "inner");
    assert!(!forwarded.contains_key("mcp-protocol-version"));
    assert!(!forwarded.contains_key("mcp-session-id"));
}
