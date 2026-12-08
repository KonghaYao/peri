//! OpenAI-compatible passthrough contract (`/v1/chat/completions`, `/v1/models`).
//!
//! The LLM gateway is a local axum stub. The assertions cover the Bearer gate,
//! alias-only model listing, request rewriting (model and Authorization), SSE
//! byte-for-byte forwarding, non-stream JSON, error mapping, the disabled
//! switch, and settings-document parsing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, Method, Request, StatusCode, Uri};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use serde_json::{json, Map, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use peri_swarm::bootstrap::SETTINGS_JSON_ENV;
use peri_swarm::config::{
    ConfigError, SwarmConfig, API_KEY_ENV, SETTINGS_PATH_ENV, WORKSPACE_ROOT_ENV,
};
use peri_swarm::http::openai::{OpenAiPassthrough, OPENAI_PASSTHROUGH_ENV};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig};

/// Deployment Bearer accepted by the gateway under test.
const TOKEN: &str = "test-deployment-key";
/// Gateway client key from the settings document. Never a real credential.
const CLIENT_KEY: &str = "test-gateway-client-key";
const ALIAS: &str = "sonnet";
const ROUTE: &str = "route-sonnet-internal";
const OTHER_ALIAS: &str = "haiku";
const OTHER_ROUTE: &str = "route-haiku-internal";

const JSON_BODY: &str = r#"{"id":"chatcmpl-json","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}]}"#;
const SSE_CHUNKS: [&[u8]; 3] = [
    b"data: {\"id\":\"chatcmpl-sse\",\"choices\":[{\"delta\":{\"content\":\"he\"}}]}\n\n",
    b"data: {\"id\":\"chatcmpl-sse\",\"choices\":[{\"delta\":{\"content\":\"llo\"}}]}\n\n",
    b"data: [DONE]\n\n",
];

// ── gateway stub ────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
enum StubReply {
    Json,
    Sse,
    Failure {
        status: StatusCode,
        body: &'static str,
        retry_after: Option<&'static str>,
    },
}

#[derive(Clone, Debug)]
struct SeenRequest {
    path: String,
    authorization: Option<String>,
    accept: Option<String>,
    content_type: Option<String>,
    body: Vec<u8>,
}

struct GatewayStub {
    reply: StubReply,
    seen: Mutex<Vec<SeenRequest>>,
}

impl GatewayStub {
    fn requests(&self) -> Vec<SeenRequest> {
        self.seen.lock().expect("stub lock").clone()
    }
}

fn header_text(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

async fn gateway_chat(
    State(stub): State<Arc<GatewayStub>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    stub.seen.lock().expect("stub lock").push(SeenRequest {
        path: uri.path().to_owned(),
        authorization: header_text(&headers, header::AUTHORIZATION),
        accept: header_text(&headers, header::ACCEPT),
        content_type: header_text(&headers, header::CONTENT_TYPE),
        body: body.to_vec(),
    });
    match stub.reply {
        StubReply::Json => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .header("x-request-id", "req-json")
            .body(Body::from(JSON_BODY))
            .expect("json stub response"),
        StubReply::Sse => {
            let chunks = futures::stream::iter(
                SSE_CHUNKS
                    .iter()
                    .map(|chunk| Ok::<Bytes, std::io::Error>(Bytes::from_static(chunk))),
            );
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .header("x-request-id", "req-sse")
                .body(Body::from_stream(chunks))
                .expect("sse stub response")
        }
        StubReply::Failure {
            status,
            body,
            retry_after,
        } => {
            let mut builder = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(value) = retry_after {
                builder = builder.header(header::RETRY_AFTER, value);
            }
            builder
                .body(Body::from(body))
                .expect("failure stub response")
        }
    }
}

async fn start_gateway(reply: StubReply) -> (String, Arc<GatewayStub>) {
    let stub = Arc::new(GatewayStub {
        reply,
        seen: Mutex::new(Vec::new()),
    });
    let router = Router::new()
        .route("/v1/chat/completions", post(gateway_chat))
        .with_state(Arc::clone(&stub));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind gateway stub");
    let addr = listener.local_addr().expect("gateway stub addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    // The compose settings document names the `/v1` root; the gateway appends
    // `/chat/completions` to it.
    (format!("http://{addr}/v1"), stub)
}

// ── settings and router harness ─────────────────────────────────────────────

fn settings_document(
    base_url: &str,
    profiles: &[(&str, &str)],
    active_alias: Option<&str>,
) -> String {
    let profiles = profiles
        .iter()
        .map(|(alias, route)| {
            (
                (*alias).to_owned(),
                json!({ "provider": "llm-gateway", "model": route }),
            )
        })
        .collect::<Map<String, Value>>();
    let mut config = json!({
        "providers": [{
            "id": "llm-gateway",
            "type": "openai",
            "apiKey": CLIENT_KEY,
            "baseUrl": base_url,
        }],
        "profiles": profiles,
    });
    if let Some(active) = active_alias {
        config["active_alias"] = json!(active);
    }
    json!({ "config": config }).to_string()
}

fn passthrough(document: &str) -> OpenAiPassthrough {
    OpenAiPassthrough::from_settings_document(document, SETTINGS_JSON_ENV)
        .expect("settings document")
}

fn router_with(passthrough: Option<OpenAiPassthrough>) -> (Router, TempDir) {
    let workspace = tempfile::tempdir().expect("workspace");
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config =
        Arc::new(SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config"));
    let service = Arc::new(InMemorySwarmService::in_memory(ServiceConfig::default()));
    let state = AppState::new(service, config);
    let state = match passthrough {
        Some(passthrough) => state.with_openai_passthrough(passthrough),
        None => state,
    };
    (build_router(state), workspace)
}

fn authorized(method: Method, uri: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
}

fn chat_body(model: &str) -> Body {
    Body::from(
        json!({
            "model": model,
            "messages": [{ "role": "user", "content": "hi" }],
            "stream": true,
        })
        .to_string(),
    )
}

async fn send(router: &Router, request: Request<Body>) -> Response {
    router
        .clone()
        .oneshot(request)
        .await
        .expect("router response")
}

async fn body_bytes(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec()
}

async fn error_code(response: Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = body_bytes(response).await;
    let value: Value = serde_json::from_slice(&bytes).expect("error JSON");
    let code = value["error"]["code"]
        .as_str()
        .expect("error code")
        .to_owned();
    (status, code)
}

// ── HTTP contract ───────────────────────────────────────────────────────────

#[tokio::test]
async fn both_routes_require_the_deployment_bearer() {
    let (base, _stub) = start_gateway(StubReply::Json).await;
    let (router, _workspace) = router_with(Some(passthrough(&settings_document(
        &base,
        &[(ALIAS, ROUTE)],
        None,
    ))));

    let requests = [
        Request::builder()
            .method(Method::GET)
            .uri("/v1/models")
            .body(Body::empty())
            .expect("models request"),
        Request::builder()
            .method(Method::POST)
            .uri("/v1/chat/completions")
            .header(header::CONTENT_TYPE, "application/json")
            .body(chat_body(ALIAS))
            .expect("chat request"),
    ];
    for request in requests {
        let status = send(&router, request).await.status();
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn models_lists_aliases_and_never_an_internal_route() {
    let (base, _stub) = start_gateway(StubReply::Json).await;
    let document = settings_document(
        &base,
        &[(ALIAS, ROUTE), (OTHER_ALIAS, OTHER_ROUTE)],
        Some(ALIAS),
    );
    let (router, _workspace) = router_with(Some(passthrough(&document)));

    let response = send(
        &router,
        authorized(Method::GET, "/v1/models")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json")
    );

    let bytes = body_bytes(response).await;
    let text = String::from_utf8(bytes.clone()).expect("utf8 body");
    assert!(!text.contains(ROUTE), "route name leaked: {text}");
    assert!(!text.contains(OTHER_ROUTE), "route name leaked: {text}");

    let value: Value = serde_json::from_slice(&bytes).expect("models JSON");
    assert_eq!(value["object"], "list");
    let data = value["data"].as_array().expect("data array");
    let ids = data
        .iter()
        .map(|model| model["id"].as_str().expect("model id"))
        .collect::<Vec<_>>();
    assert_eq!(ids, vec![OTHER_ALIAS, ALIAS]);
    for model in data {
        assert_eq!(model["object"], "model");
        assert_eq!(model["created"], 0);
        assert_eq!(model["owned_by"], "peri-swarm");
    }
}

#[tokio::test]
async fn chat_rewrites_the_alias_and_uses_the_gateway_client_key() {
    let (base, stub) = start_gateway(StubReply::Json).await;
    let (router, _workspace) = router_with(Some(passthrough(&settings_document(
        &base,
        &[(ALIAS, ROUTE)],
        None,
    ))));

    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        // The caller authenticates with the deployment key; that value must not
        // be the one forwarded to the gateway.
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json")
        .body(chat_body(ALIAS))
        .expect("request");
    let response = send(&router, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = body_bytes(response).await;

    let seen = stub.requests();
    assert_eq!(seen.len(), 1);
    let seen = &seen[0];
    assert_eq!(seen.path, "/v1/chat/completions");
    let expected_authorization = format!("Bearer {CLIENT_KEY}");
    let caller_authorization = format!("Bearer {TOKEN}");
    assert_eq!(
        seen.authorization.as_deref(),
        Some(expected_authorization.as_str())
    );
    assert_ne!(
        seen.authorization.as_deref(),
        Some(caller_authorization.as_str())
    );
    assert!(!seen
        .authorization
        .as_deref()
        .unwrap_or_default()
        .contains(TOKEN));
    assert_eq!(seen.content_type.as_deref(), Some("application/json"));
    assert_eq!(seen.accept.as_deref(), Some("application/json"));

    let forwarded: Value = serde_json::from_slice(&seen.body).expect("forwarded JSON");
    assert_eq!(forwarded["model"], ROUTE);
    assert_eq!(forwarded["messages"][0]["content"], "hi");
    assert_eq!(forwarded["stream"], true);
}

#[tokio::test]
async fn sse_events_are_forwarded_byte_for_byte() {
    let (base, _stub) = start_gateway(StubReply::Sse).await;
    let (router, _workspace) = router_with(Some(passthrough(&settings_document(
        &base,
        &[(ALIAS, ROUTE)],
        None,
    ))));

    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "text/event-stream")
        .body(chat_body(ALIAS))
        .expect("request");
    let response = send(&router, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-cache")
    );
    assert_eq!(
        headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        Some("req-sse")
    );

    let bytes = body_bytes(response).await;
    assert_eq!(bytes, SSE_CHUNKS.concat());
}

#[tokio::test]
async fn non_stream_json_is_forwarded_unchanged() {
    let (base, _stub) = start_gateway(StubReply::Json).await;
    let (router, _workspace) = router_with(Some(passthrough(&settings_document(
        &base,
        &[(ALIAS, ROUTE)],
        None,
    ))));

    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(chat_body(ALIAS))
        .expect("request");
    let response = send(&router, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json")
    );
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        Some("req-json")
    );
    assert_eq!(body_bytes(response).await, JSON_BODY.as_bytes());
}

#[tokio::test]
async fn unknown_alias_is_404_and_malformed_requests_are_400() {
    let (base, stub) = start_gateway(StubReply::Json).await;
    let (router, _workspace) = router_with(Some(passthrough(&settings_document(
        &base,
        &[(ALIAS, ROUTE)],
        None,
    ))));

    let cases = [
        (
            json!({ "model": "not-configured" }).to_string(),
            StatusCode::NOT_FOUND,
            "model_not_found",
        ),
        (
            json!({ "messages": [] }).to_string(),
            StatusCode::BAD_REQUEST,
            "invalid_input",
        ),
        (
            json!({ "model": 7 }).to_string(),
            StatusCode::BAD_REQUEST,
            "invalid_input",
        ),
        (
            json!([{ "model": ALIAS }]).to_string(),
            StatusCode::BAD_REQUEST,
            "invalid_input",
        ),
        (
            "not json".to_owned(),
            StatusCode::BAD_REQUEST,
            "invalid_input",
        ),
    ];
    for (body, expected_status, expected_code) in cases {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/v1/chat/completions")
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.clone()))
            .expect("request");
        let (status, code) = error_code(send(&router, request).await).await;
        assert_eq!(status, expected_status, "body: {body}");
        assert_eq!(code, expected_code, "body: {body}");
    }
    assert!(
        stub.requests().is_empty(),
        "a rejected request must not reach the gateway"
    );
}

#[tokio::test]
async fn an_unreachable_gateway_is_502() {
    // Port 9 is the conventional discard port: nothing serves HTTP there.
    let document = settings_document("http://127.0.0.1:9/v1", &[(ALIAS, ROUTE)], None);
    let (router, _workspace) = router_with(Some(passthrough(&document)));
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(chat_body(ALIAS))
        .expect("request");
    let response = send(&router, request).await;
    let status = response.status();
    let bytes = body_bytes(response).await;
    assert_eq!(
        status,
        StatusCode::BAD_GATEWAY,
        "body={}",
        String::from_utf8_lossy(&bytes)
    );
    let value: Value = serde_json::from_slice(&bytes).expect("error JSON");
    assert_eq!(value["error"]["code"], "upstream_unavailable");
}

/// A gateway fault that names the provider and its internal address. The
/// passthrough must never relay this body across the trust boundary.
const LEAKY_GATEWAY_FAULT: &str = r#"{"error":{"message":"provider 'dead' at 127.0.0.1:1 could not be reached","type":"upstream","code":"upstream"}}"#;
/// A provider error that names the upstream model instead of our route.
const LEAKY_PROVIDER_ERROR: &str =
    r#"{"error":{"message":"model deepseek-chat does not exist","type":"invalid_request_error"}}"#;

#[tokio::test]
async fn gateway_faults_are_normalized_without_provider_details() {
    let (base, _stub) = start_gateway(StubReply::Failure {
        status: StatusCode::BAD_GATEWAY,
        body: LEAKY_GATEWAY_FAULT,
        retry_after: None,
    })
    .await;
    let (router, _workspace) = router_with(Some(passthrough(&settings_document(
        &base,
        &[(ALIAS, ROUTE)],
        None,
    ))));
    let request = authorized(Method::POST, "/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(chat_body(ALIAS))
        .expect("request");

    let response = send(&router, request).await;
    let status = response.status();
    let text = String::from_utf8(body_bytes(response).await).expect("utf8");
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(text.contains("upstream_unavailable"), "body={text}");
    assert!(!text.contains("provider"), "body={text}");
    assert!(!text.contains("127.0.0.1"), "body={text}");
}

#[tokio::test]
async fn rate_limits_keep_the_status_and_retry_after() {
    let (base, _stub) = start_gateway(StubReply::Failure {
        status: StatusCode::TOO_MANY_REQUESTS,
        body: LEAKY_GATEWAY_FAULT,
        retry_after: Some("7"),
    })
    .await;
    let (router, _workspace) = router_with(Some(passthrough(&settings_document(
        &base,
        &[(ALIAS, ROUTE)],
        None,
    ))));
    let request = authorized(Method::POST, "/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(chat_body(ALIAS))
        .expect("request");

    let response = send(&router, request).await;
    let status = response.status();
    let retry_after = response.headers().get(header::RETRY_AFTER).cloned();
    let text = String::from_utf8(body_bytes(response).await).expect("utf8");
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        retry_after.as_ref().and_then(|value| value.to_str().ok()),
        Some("7")
    );
    assert!(text.contains("rate_limited"), "body={text}");
    assert!(!text.contains("127.0.0.1"), "body={text}");
}

#[tokio::test]
async fn client_errors_are_normalized_without_the_upstream_model() {
    let (base, _stub) = start_gateway(StubReply::Failure {
        status: StatusCode::BAD_REQUEST,
        body: LEAKY_PROVIDER_ERROR,
        retry_after: None,
    })
    .await;
    let (router, _workspace) = router_with(Some(passthrough(&settings_document(
        &base,
        &[(ALIAS, ROUTE)],
        None,
    ))));
    let request = authorized(Method::POST, "/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(chat_body(ALIAS))
        .expect("request");

    let response = send(&router, request).await;
    let status = response.status();
    let text = String::from_utf8(body_bytes(response).await).expect("utf8");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text.contains("invalid_input"), "body={text}");
    assert!(!text.contains("deepseek-chat"), "body={text}");
}

#[tokio::test]
async fn the_disabled_switch_answers_404() {
    let (router, _workspace) = router_with(None);

    let models = send(
        &router,
        authorized(Method::GET, "/v1/models")
            .body(Body::empty())
            .expect("models request"),
    )
    .await;
    assert_eq!(
        error_code(models).await,
        (StatusCode::NOT_FOUND, "passthrough_disabled".to_owned())
    );

    let chat = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(chat_body(ALIAS))
        .expect("chat request");
    assert_eq!(
        error_code(send(&router, chat).await).await,
        (StatusCode::NOT_FOUND, "passthrough_disabled".to_owned())
    );
}

// ── settings parsing ────────────────────────────────────────────────────────

fn parse_config(env: &HashMap<String, String>) -> Result<Option<OpenAiPassthrough>, ConfigError> {
    OpenAiPassthrough::from_env_map(|name| env.get(name).cloned())
}

fn invalid_reason<T: std::fmt::Debug>(
    result: Result<T, ConfigError>,
    expected_variable: &'static str,
) -> String {
    match result {
        Err(ConfigError::Invalid { variable, reason }) => {
            assert_eq!(variable, expected_variable);
            reason
        }
        other => panic!("expected ConfigError::Invalid, got {other:?}"),
    }
}

#[tokio::test]
async fn a_profile_must_reference_an_existing_provider() {
    let document = json!({
        "config": {
            "providers": [],
            "profiles": { "sonnet": { "provider": "missing", "model": "route" } }
        }
    })
    .to_string();
    let reason = invalid_reason(
        OpenAiPassthrough::from_settings_document(&document, SETTINGS_JSON_ENV),
        SETTINGS_JSON_ENV,
    );
    assert!(reason.contains("unknown provider"), "{reason}");
}

#[tokio::test]
async fn profiles_must_share_one_provider() {
    let document = json!({
        "config": {
            "providers": [
                { "id": "a", "type": "openai", "apiKey": CLIENT_KEY, "baseUrl": "http://127.0.0.1:9/v1" },
                { "id": "b", "type": "openai", "apiKey": CLIENT_KEY, "baseUrl": "http://127.0.0.1:9/v1" }
            ],
            "profiles": {
                "sonnet": { "provider": "a", "model": "route-a" },
                "haiku": { "provider": "b", "model": "route-b" }
            }
        }
    })
    .to_string();
    let reason = invalid_reason(
        OpenAiPassthrough::from_settings_document(&document, SETTINGS_JSON_ENV),
        SETTINGS_JSON_ENV,
    );
    assert!(reason.contains("same provider"), "{reason}");
}

#[tokio::test]
async fn https_and_query_base_urls_are_rejected() {
    for base_url in [
        "https://llm-gateway:8080/v1",
        "http://llm-gateway:8080/v1?token=x",
    ] {
        let document = settings_document(base_url, &[(ALIAS, ROUTE)], None);
        let reason = invalid_reason(
            OpenAiPassthrough::from_settings_document(&document, SETTINGS_JSON_ENV),
            SETTINGS_JSON_ENV,
        );
        assert!(
            reason.contains("http") || reason.contains("query"),
            "baseUrl {base_url}: {reason}"
        );
    }
}

#[tokio::test]
async fn empty_profiles_are_rejected() {
    let document = json!({ "config": { "providers": [], "profiles": {} } }).to_string();
    let reason = invalid_reason(
        OpenAiPassthrough::from_settings_document(&document, SETTINGS_JSON_ENV),
        SETTINGS_JSON_ENV,
    );
    assert!(reason.contains("at least one alias"), "{reason}");
}

#[tokio::test]
async fn an_unconfigured_or_unknown_active_alias_is_rejected() {
    for active in ["opus", "custom"] {
        let document = json!({
            "config": {
                "active_alias": active,
                "providers": [{
                    "id": "llm-gateway",
                    "type": "openai",
                    "apiKey": CLIENT_KEY,
                    "baseUrl": "http://127.0.0.1:9/v1"
                }],
                "profiles": { "sonnet": { "provider": "llm-gateway", "model": "route" } }
            }
        })
        .to_string();
        let reason = invalid_reason(
            OpenAiPassthrough::from_settings_document(&document, SETTINGS_JSON_ENV),
            SETTINGS_JSON_ENV,
        );
        assert!(reason.contains("active_alias"), "{active}: {reason}");
        assert!(
            reason.contains("fable") && reason.contains("haiku"),
            "the startup error must name the valid slots: {active}: {reason}"
        );
    }
}

/// `/v1/models` and managed-agent create share one profile model: an unknown
/// `profiles.*` key is warned about and filtered, never advertised, while the
/// known slots keep serving and routing.
#[tokio::test]
async fn models_derive_from_the_typed_profile_slots_only() {
    let (base_url, stub) = start_gateway(StubReply::Json).await;
    let document = settings_document(&base_url, &[(ALIAS, ROUTE)], None);
    // Add a custom slot next to the known one; the typed model ignores it.
    let mut value: Value = serde_json::from_str(&document).expect("settings JSON");
    value["config"]["profiles"]["custom"] = json!({
        "provider": "llm-gateway",
        "model": "route-custom",
    });
    let document = value.to_string();

    let passthrough = passthrough(&document);
    assert_eq!(passthrough.aliases().collect::<Vec<_>>(), vec![ALIAS]);

    let (router, _workspace) = router_with(Some(passthrough));
    let models = send(
        &router,
        authorized(Method::GET, "/v1/models")
            .body(Body::empty())
            .expect("models request"),
    )
    .await;
    assert_eq!(models.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(models.into_body(), 64 * 1024)
            .await
            .expect("models body"),
    )
    .expect("models JSON");
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter_map(|model| model["id"].as_str())
        .collect();
    assert_eq!(ids, vec![ALIAS], "unknown slots must not be advertised");

    // A custom alias is not routable, exactly like a create would reject it.
    let chat = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(chat_body("custom"))
        .expect("chat request");
    assert_eq!(
        error_code(send(&router, chat).await).await,
        (StatusCode::NOT_FOUND, "model_not_found".to_owned())
    );
    assert!(
        stub.requests().is_empty(),
        "no upstream call for an unknown alias"
    );

    // The listed alias still routes to its configured model.
    let chat = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(chat_body(ALIAS))
        .expect("chat request");
    assert_eq!(send(&router, chat).await.status(), StatusCode::OK);
    assert_eq!(stub.requests().len(), 1);
}

#[tokio::test]
async fn only_unknown_profile_slots_fail_the_passthrough_start() {
    let document = json!({
        "config": {
            "providers": [{
                "id": "llm-gateway",
                "type": "openai",
                "apiKey": CLIENT_KEY,
                "baseUrl": "http://127.0.0.1:9/v1"
            }],
            "profiles": {
                "custom": { "provider": "llm-gateway", "model": "route" },
                "another": { "provider": "llm-gateway", "model": "route" }
            }
        }
    })
    .to_string();
    let reason = invalid_reason(
        OpenAiPassthrough::from_settings_document(&document, SETTINGS_JSON_ENV),
        SETTINGS_JSON_ENV,
    );
    assert!(reason.contains("at least one alias"), "{reason}");
    assert!(
        reason.contains("another") && reason.contains("custom"),
        "{reason}"
    );
    assert!(
        reason.contains("sonnet") && reason.contains("haiku"),
        "{reason}"
    );
}

#[tokio::test]
async fn settings_path_wins_over_settings_json() {
    let directory = tempfile::tempdir().expect("settings directory");
    let path = directory.path().join("settings.json");
    let path_document =
        settings_document("http://127.0.0.1:9/v1", &[("sonnet", "path-route")], None);
    std::fs::write(&path, path_document).expect("write settings path");
    let json_document =
        settings_document("http://127.0.0.1:9/v1", &[("haiku", "json-route")], None);
    let env = HashMap::from([
        (OPENAI_PASSTHROUGH_ENV.to_owned(), "1".to_owned()),
        (
            SETTINGS_PATH_ENV.to_owned(),
            path.to_string_lossy().into_owned(),
        ),
        (SETTINGS_JSON_ENV.to_owned(), json_document),
    ]);

    let passthrough = parse_config(&env)
        .expect("config")
        .expect("passthrough enabled");
    assert_eq!(passthrough.aliases().collect::<Vec<_>>(), vec!["sonnet"]);
}

#[tokio::test]
async fn an_unreadable_settings_path_fails_even_with_valid_json() {
    let directory = tempfile::tempdir().expect("settings directory");
    let missing = directory.path().join("absent.json");
    let env = HashMap::from([
        (OPENAI_PASSTHROUGH_ENV.to_owned(), "1".to_owned()),
        (
            SETTINGS_PATH_ENV.to_owned(),
            missing.to_string_lossy().into_owned(),
        ),
        (
            SETTINGS_JSON_ENV.to_owned(),
            settings_document("http://127.0.0.1:9/v1", &[(ALIAS, ROUTE)], None),
        ),
    ]);

    let reason = invalid_reason(parse_config(&env), SETTINGS_PATH_ENV);
    assert!(reason.contains("cannot read"), "{reason}");
}

#[tokio::test]
async fn enabled_without_a_settings_source_fails_the_start() {
    let env = HashMap::from([(OPENAI_PASSTHROUGH_ENV.to_owned(), "yes".to_owned())]);
    let reason = invalid_reason(parse_config(&env), OPENAI_PASSTHROUGH_ENV);
    assert!(reason.contains(SETTINGS_PATH_ENV), "{reason}");
    assert!(reason.contains(SETTINGS_JSON_ENV), "{reason}");
}

#[tokio::test]
async fn the_default_switch_is_off() {
    assert!(parse_config(&HashMap::new())
        .expect("disabled config")
        .is_none());
    let off = HashMap::from([(OPENAI_PASSTHROUGH_ENV.to_owned(), "0".to_owned())]);
    assert!(parse_config(&off).expect("disabled config").is_none());
}

#[tokio::test]
async fn debug_never_renders_the_gateway_client_key() {
    let document = settings_document("http://127.0.0.1:9/v1", &[(ALIAS, ROUTE)], None);
    let passthrough = passthrough(&document);
    let rendered = format!("{passthrough:?}");
    assert!(!rendered.contains(CLIENT_KEY), "{rendered}");
    assert!(rendered.contains("<redacted>"), "{rendered}");
}

#[tokio::test]
async fn an_invalid_switch_fails_the_start() {
    let env = HashMap::from([(OPENAI_PASSTHROUGH_ENV.to_owned(), "maybe".to_owned())]);
    let reason = invalid_reason(parse_config(&env), OPENAI_PASSTHROUGH_ENV);
    assert!(reason.contains("1/true/yes/on"), "{reason}");
}
