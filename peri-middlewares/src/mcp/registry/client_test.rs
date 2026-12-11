//! Registry 客户端线缆测试：本地 stub HTTP + peri-mcp-core fixtures。

use super::*;
use peri_mcp_core::registry::{exact_version_path, list_servers_page_path, search_servers_path};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

/// 分块响应的单块大小；足以让客户端在超过上限时停在传输中途。
const STUB_CHUNK_BYTES: usize = 16 * 1024;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../peri-mcp-core/tests/fixtures/registry")
        .join(name)
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).unwrap_or_else(|e| panic!("read fixture {name}: {e}"))
}

#[derive(Clone, Default)]
struct StubResponse {
    status: u16,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
    /// 不发送 Content-Length，改用 chunked 传输（覆盖无长度声明的响应路径）。
    chunked: bool,
    /// chunked 路径已成功写入 socket 的正文字节数，用于断言客户端提前停止读取。
    sent_bytes: Option<Arc<AtomicUsize>>,
}

impl StubResponse {
    fn ok_fixture(name: &str) -> Self {
        Self {
            status: 200,
            body: fixture_bytes(name),
            headers: vec![("Content-Type".into(), "application/json".into())],
            ..Self::default()
        }
    }

    fn status_body(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.as_bytes().to_vec(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            ..Self::default()
        }
    }

    fn chunked(status: u16, body: Vec<u8>) -> (Self, Arc<AtomicUsize>) {
        let sent = Arc::new(AtomicUsize::new(0));
        (
            Self {
                status,
                body,
                headers: vec![("Content-Type".into(), "application/json".into())],
                chunked: true,
                sent_bytes: Some(Arc::clone(&sent)),
            },
            sent,
        )
    }
}

#[derive(Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
}

struct MockRegistry {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    base_url: String,
    _task: tokio::task::JoinHandle<()>,
}

impl MockRegistry {
    async fn start(routes: HashMap<String, StubResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let routes = Arc::new(Mutex::new(routes));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let routes_task = routes.clone();
        let requests_task = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes_task.clone();
                let requests = requests_task.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_one(&mut socket, routes, requests).await {
                        tracing::debug!("mock registry connection ended: {e}");
                    }
                });
            }
        });
        Self {
            requests,
            base_url,
            _task: task,
        }
    }

    fn client(&self) -> RegistryClient {
        RegistryClient::with_http_client(&self.base_url, reqwest::Client::new()).unwrap()
    }

    async fn last_request(&self) -> RecordedRequest {
        let guard = self.requests.lock().await;
        guard
            .last()
            .cloned()
            .expect("expected at least one request")
    }
}

async fn handle_one(
    socket: &mut tokio::net::TcpStream,
    routes: Arc<Mutex<HashMap<String, StubResponse>>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 4096];
        let n = socket.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        if buf.len() > 64 * 1024 {
            return Ok(());
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_text.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    requests.lock().await.push(RecordedRequest {
        method: method.clone(),
        target: target.clone(),
        headers: headers.clone(),
    });

    let path_key = target.split('#').next().unwrap_or(target.as_str());
    let response = {
        let guard = routes.lock().await;
        guard
            .get(path_key)
            .cloned()
            .or_else(|| guard.get("*").cloned())
            .unwrap_or_else(|| StubResponse::status_body(404, r#"{"error":"missing stub"}"#))
    };

    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Error",
    };

    let mut out = if response.chunked {
        format!(
            "HTTP/1.1 {} {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n",
            response.status, reason
        )
    } else {
        format!(
            "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            response.status,
            reason,
            response.body.len()
        )
    };
    for (k, v) in &response.headers {
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    socket.write_all(out.as_bytes()).await?;
    if response.chunked {
        for chunk in response.body.chunks(STUB_CHUNK_BYTES) {
            socket
                .write_all(format!("{:X}\r\n", chunk.len()).as_bytes())
                .await?;
            socket.write_all(chunk).await?;
            socket.write_all(b"\r\n").await?;
            if let Some(sent) = &response.sent_bytes {
                sent.fetch_add(chunk.len(), Ordering::SeqCst);
            }
        }
        socket.write_all(b"0\r\n\r\n").await?;
    } else {
        socket.write_all(&response.body).await?;
    }
    Ok(())
}

fn list_path(limit: u32) -> String {
    peri_mcp_core::registry::list_servers_path(limit)
}

#[tokio::test]
async fn list_latest_uses_accept_json_and_parses_fixture() {
    let path = list_path(5);
    let mut routes = HashMap::new();
    routes.insert(
        path.clone(),
        StubResponse::ok_fixture("list_latest_limit5.json"),
    );
    let mock = MockRegistry::start(routes).await;
    let client = mock.client();

    let result = client.list_latest(Some(5)).await.unwrap();
    assert_eq!(result.response.servers.len(), 5);
    assert_eq!(
        result.response.metadata.next_cursor.as_deref(),
        Some("ac.tandem/docs-mcp:0.3.2")
    );

    let req = mock.last_request().await;
    assert_eq!(req.method, "GET");
    assert_eq!(req.target, path);
    assert_eq!(
        req.headers.get("accept").map(String::as_str),
        Some("application/json")
    );
    assert!(
        !req.headers.contains_key("authorization"),
        "anonymous browse must not send credentials"
    );
}

#[tokio::test]
async fn search_and_next_page_preserve_filters() {
    let search_path = search_servers_path("filesystem", 30);
    let page_path = list_servers_page_path(Some("filesystem"), 2, "ac.inference.sh/mcp:2.0.1");
    let mut routes = HashMap::new();
    routes.insert(
        search_path.clone(),
        StubResponse::ok_fixture("search_filesystem.json"),
    );
    routes.insert(
        page_path.clone(),
        StubResponse::ok_fixture("list_page2_cursor.json"),
    );
    let mock = MockRegistry::start(routes).await;
    let client = mock.client();

    let search = client.search("filesystem", None).await.unwrap();
    assert!(!search.response.servers.is_empty());
    assert_eq!(mock.last_request().await.target, search_path);

    let page = client
        .next_page(Some("filesystem"), Some(2), "ac.inference.sh/mcp:2.0.1")
        .await
        .unwrap();
    assert_eq!(page.response.servers.len(), 2);
    assert_eq!(mock.last_request().await.target, page_path);
    assert!(page.request_id > search.request_id);
}

#[tokio::test]
async fn empty_search_falls_back_to_list() {
    let path = list_path(30);
    let mut routes = HashMap::new();
    routes.insert(
        path.clone(),
        StubResponse::ok_fixture("list_latest_limit5.json"),
    );
    let mock = MockRegistry::start(routes).await;
    let client = mock.client();
    let _ = client.search("   ", None).await.unwrap();
    assert_eq!(mock.last_request().await.target, path);
}

#[tokio::test]
async fn versions_and_details_encode_name_once() {
    let versions = peri_mcp_core::registry::versions_path("com.pulsemcp/remote-filesystem");
    let latest = peri_mcp_core::registry::latest_version_path("com.pulsemcp/remote-filesystem");
    let exact = exact_version_path("com.pulsemcp/remote-filesystem", "0.1.5");
    assert!(versions.contains("com.pulsemcp%2Fremote-filesystem"));
    assert!(exact.contains("com.pulsemcp%2Fremote-filesystem"));

    let mut routes = HashMap::new();
    routes.insert(
        versions.clone(),
        StubResponse::ok_fixture("versions_npm.json"),
    );
    routes.insert(latest.clone(), StubResponse::ok_fixture("detail_npm.json"));
    routes.insert(exact.clone(), StubResponse::ok_fixture("detail_npm.json"));
    let mock = MockRegistry::start(routes).await;
    let client = mock.client();

    let v = client
        .versions("com.pulsemcp/remote-filesystem")
        .await
        .unwrap();
    assert!(!v.response.servers.is_empty());

    let d = client
        .latest_detail("com.pulsemcp/remote-filesystem")
        .await
        .unwrap();
    assert_eq!(d.response.server.name, "com.pulsemcp/remote-filesystem");

    let e = client
        .exact_detail("com.pulsemcp/remote-filesystem", "0.1.5")
        .await
        .unwrap();
    assert_eq!(e.response.server.version, "0.1.5");
}

#[tokio::test]
async fn maps_status_errors_including_retry_after() {
    let path = list_path(30);
    let cases: Vec<(u16, Option<&str>, fn(&RegistryClientError) -> bool)> = vec![
        (400, None, |e| {
            matches!(e, RegistryClientError::BadRequest { .. })
        }),
        (401, None, |e| {
            matches!(e, RegistryClientError::Unauthorized { .. })
        }),
        (403, None, |e| {
            matches!(e, RegistryClientError::Forbidden { .. })
        }),
        (404, None, |e| {
            matches!(e, RegistryClientError::NotFound { .. })
        }),
        (422, None, |e| {
            matches!(e, RegistryClientError::Unprocessable { .. })
        }),
        (500, None, |e| {
            matches!(e, RegistryClientError::Server { status: 500, .. })
        }),
    ];

    for (status, _, pred) in cases {
        let mut routes = HashMap::new();
        routes.insert(
            path.clone(),
            StubResponse::status_body(status, r#"{"err":true}"#),
        );
        let mock = MockRegistry::start(routes).await;
        let err = mock.client().list_latest(None).await.unwrap_err();
        assert!(pred(&err), "status {status} mapped incorrectly: {err:?}");
        assert_eq!(err.http_status(), Some(status));
    }

    let mut routes = HashMap::new();
    let mut limited = StubResponse::status_body(429, r#"{"error":"slow down"}"#);
    limited.headers.push(("Retry-After".into(), "7".into()));
    routes.insert(path.clone(), limited);
    let mock = MockRegistry::start(routes).await;
    let err = mock.client().list_latest(None).await.unwrap_err();
    match err {
        RegistryClientError::RateLimited {
            retry_after: Some(d),
            ..
        } => assert_eq!(d.as_secs(), 7),
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

#[tokio::test]
async fn invalid_json_is_typed_error() {
    let mock = MockRegistry::start({
        let mut r = HashMap::new();
        r.insert(
            list_path(30),
            StubResponse {
                status: 200,
                body: b"{not-json".to_vec(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                ..StubResponse::default()
            },
        );
        r
    })
    .await;
    let err = mock.client().list_latest(None).await.unwrap_err();
    assert!(matches!(err, RegistryClientError::InvalidJson(_)));
}

#[tokio::test]
async fn does_not_invoke_convert_on_browse() {
    // 契约：浏览只返回 DTO；安装计划由调用方显式 convert。
    let path = peri_mcp_core::registry::latest_version_path("org.example/search");
    let mut routes = HashMap::new();
    routes.insert(path, StubResponse::ok_fixture("design_npm_detail.json"));
    let mock = MockRegistry::start(routes).await;
    let detail = mock
        .client()
        .latest_detail("org.example/search")
        .await
        .unwrap();
    assert_eq!(detail.response.server.name, "org.example/search");
    // 仅证明 client 模块表面没有副作用路径：返回的是 RegistryServerDetail。
    let _ = detail.response.server.version;
}

#[test]
fn official_client_defaults_to_https_base() {
    let client = RegistryClient::official().unwrap();
    assert_eq!(client.base_url(), OFFICIAL_BASE_URL);
}

/// 默认客户端不得跟随重定向：否则 HTTPS/回环基址校验会被 30x 到非回环 http 绕过。
#[tokio::test]
async fn default_client_rejects_redirect_to_non_loopback_http() {
    let path = list_path(30);
    let mut routes = HashMap::new();
    let mut redirect = StubResponse::status_body(302, "");
    redirect.headers.push((
        "Location".into(),
        "http://example.invalid/v0.1/servers?version=latest&limit=30".into(),
    ));
    routes.insert(path, redirect);
    let mock = MockRegistry::start(routes).await;

    // 使用默认出站策略（Policy::none），不是测试里宽松的 Client::new()。
    let client = RegistryClient::new(&mock.base_url).expect("loopback HTTP base allowed");
    let err = client
        .list_latest(None)
        .await
        .expect_err("redirect must not be followed");
    match err {
        RegistryClientError::UnexpectedStatus { status: 302, .. }
        | RegistryClientError::RedirectLimit => {}
        other => panic!("expected unfollowed 302 / redirect refusal, got {other:?}"),
    }
    // 仅应命中 mock 一次；evil Location 主机不得被请求。
    assert_eq!(mock.requests.lock().await.len(), 1);
}

#[tokio::test]
async fn chunked_response_without_content_length_stops_at_limit() {
    // §11：没有 Content-Length 时也必须边读边限流；body 远大于 socket 缓冲，
    // 客户端若等读完再判断，服务端会把整份 body 写完。
    let path = list_path(30);
    let body_len = MAX_RESPONSE_BYTES * 8;
    let (stub, sent) = StubResponse::chunked(200, vec![b'x'; body_len]);
    let mut routes = HashMap::new();
    routes.insert(path, stub);
    let mock = MockRegistry::start(routes).await;

    let err = mock.client().list_latest(None).await.unwrap_err();
    assert!(matches!(
        err,
        RegistryClientError::ResponseTooLarge { limit } if limit == MAX_RESPONSE_BYTES
    ));

    // 让仍可能缓存中的写先生效，再断言服务端没有写完。
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let sent = sent.load(Ordering::SeqCst);
    assert!(
        sent < body_len,
        "client must stop reading as soon as the limit is crossed (sent {sent} of {body_len})"
    );
}

#[tokio::test]
async fn chunked_error_response_is_limited_but_keeps_preview() {
    let path = list_path(30);
    // 小错误体：仍按既有契约只保留 512 字节预览。
    let (small, _) = StubResponse::chunked(500, vec![b'e'; 600]);
    let mut routes = HashMap::new();
    routes.insert(path.clone(), small);
    let mock = MockRegistry::start(routes).await;
    let err = mock.client().list_latest(None).await.unwrap_err();
    match err {
        RegistryClientError::Server { status, body } => {
            assert_eq!(status, 500);
            assert_eq!(body.len(), 512, "error preview stays bounded");
        }
        other => panic!("expected bounded preview on HTTP 500, got {other:?}"),
    }

    // 大错误体同样受 2 MiB 上限，不因状态错误而整份读入。
    let (large, _) = StubResponse::chunked(500, vec![b'e'; MAX_RESPONSE_BYTES * 8]);
    let mut routes = HashMap::new();
    routes.insert(path, large);
    let mock = MockRegistry::start(routes).await;
    let err = mock.client().list_latest(None).await.unwrap_err();
    assert!(matches!(
        err,
        RegistryClientError::ResponseTooLarge { limit } if limit == MAX_RESPONSE_BYTES
    ));
}

#[test]
fn parse_retry_after_seconds() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        reqwest::header::HeaderValue::from_static("12"),
    );
    assert_eq!(
        parse_retry_after(&headers),
        Some(std::time::Duration::from_secs(12))
    );
}
