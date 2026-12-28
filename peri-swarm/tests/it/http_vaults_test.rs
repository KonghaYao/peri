//! OpenAI 兼容 Vault / credential HTTP 契约（设计稿 §1、§9 阶段 2）。
//!
//! 所有用例使用合成 canary，断言公开投影、门禁、分页与错误信封，并确认
//! 写只读秘密从不回到任何响应。

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use peri_swarm::config::{
    SwarmConfig, VaultConfig, API_KEY_ENV, SSE_HEARTBEAT_MS_ENV, WORKSPACE_ROOT_ENV,
};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use peri_swarm::vaults::VaultService;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

mod vault_resource;

const TOKEN: &str = "test-deployment-key";
const AUTH: (&str, &str) = ("authorization", "Bearer test-deployment-key");
const BETA: (&str, &str) = ("openai-beta", "agents=v1");

struct Harness {
    router: Router,
    _workspace: TempDir,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    json: Value,
    text: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    fn error_code(&self) -> &str {
        self.json["error"]["code"].as_str().unwrap_or("")
    }

    fn error_type(&self) -> &str {
        self.json["error"]["type"].as_str().unwrap_or("")
    }

    fn error_param(&self) -> Option<&str> {
        self.json["error"]["param"].as_str()
    }
}

fn config_for(workspace: &TempDir) -> SwarmConfig {
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
        (SSE_HEARTBEAT_MS_ENV.to_owned(), "15000".to_owned()),
    ]);
    SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config")
}

fn synthetic_key() -> String {
    let mut bytes = [0_u8; 32];
    SystemRandom::new().fill(&mut bytes).expect("random");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn vault_service(enabled: bool) -> Arc<VaultService> {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let key = enabled.then(|| {
        let env = HashMap::from([
            ("PERI_SWARM_VAULTS_ENABLED".to_owned(), "true".to_owned()),
            ("PERI_SWARM_VAULT_KEY".to_owned(), synthetic_key()),
        ]);
        VaultConfig::from_env_map(&|name: &str| env.get(name).cloned())
            .expect("vault config")
            .key()
            .cloned()
            .expect("vault key")
    });
    Arc::new(VaultService::new(store, key))
}

fn harness_with(vaults: Option<Arc<VaultService>>) -> Harness {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = Arc::new(config_for(&workspace));
    let service = Arc::new(InMemorySwarmService::in_memory(ServiceConfig::default()));
    // `/v1/agents/{agent_id}` also owns the `/v1/agents/vaults` path; the
    // registry makes that an ordinary unknown-agent 404 instead of the
    // registry-unavailable 503 this vault-only harness would otherwise hit.
    let registry: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let mut state = AppState::new(service, config).with_registry(registry);
    if let Some(vaults) = vaults {
        state = state.with_vaults(vaults);
    }
    Harness {
        router: build_router(state),
        _workspace: workspace,
    }
}

fn harness() -> Harness {
    harness_with(Some(vault_service(true)))
}

async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    body: Body,
    headers: &[(&str, &str)],
) -> Reply {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Reply {
        status,
        headers,
        json,
        text,
    }
}

/// 标准调用：部署 Bearer + `OpenAI-Beta: agents=v1`；JSON body 自动带媒体类型。
async fn call(router: &Router, method: Method, uri: &str, body: Option<Value>) -> Reply {
    let mut headers = vec![AUTH, BETA];
    let body = match body {
        Some(value) => {
            headers.push(("content-type", "application/json"));
            Body::from(serde_json::to_vec(&value).expect("json"))
        }
        None => Body::empty(),
    };
    send(router, method, uri, body, &headers).await
}

async fn create_vault(harness: &Harness, body: Option<Value>) -> Value {
    let reply = call(&harness.router, Method::POST, "/v1/vaults", body).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text);
    reply.json
}

async fn create_credential(harness: &Harness, vault_id: &str, body: Value) -> Value {
    let reply = call(
        &harness.router,
        Method::POST,
        &format!("/v1/vaults/{vault_id}/credentials"),
        Some(body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text);
    reply.json
}

fn id_of(value: &Value) -> String {
    value["id"].as_str().expect("id").to_owned()
}

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().expect("object").keys().cloned().collect();
    keys.sort();
    keys
}

fn data_ids(reply: &Reply) -> Vec<String> {
    reply.json["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(id_of)
        .collect()
}

#[tokio::test]
async fn credential_lifecycle_projects_only_public_fields() {
    let harness = harness();
    let vault = create_vault(&harness, None).await;
    let vault_id = id_of(&vault);
    let secret = "canary-secret-one-7f3a9c";
    let created = create_credential(
        &harness,
        &vault_id,
        json!({
            "name": "  provider key  ",
            "metadata": {"team": "red"},
            "auth": {
                "type": "environment_variable",
                "secret_name": "SERVICE_TOKEN",
                "secret_value": secret,
                "networking": {
                    "type": "limited",
                    "allowed_hosts": ["API.Example.Test", "10.0.0.7"]
                }
            }
        }),
    )
    .await;
    assert_eq!(created["object"], json!("vault.credential"));
    assert_eq!(created["vault_id"], json!(vault_id));
    assert_eq!(created["name"], json!("provider key"));
    assert_eq!(created["metadata"], json!({"team": "red"}));
    assert_eq!(
        keys(&created),
        vec![
            "auth",
            "created_at",
            "id",
            "metadata",
            "name",
            "object",
            "updated_at",
            "vault_id"
        ]
    );
    assert_eq!(
        keys(&created["auth"]),
        vec!["networking", "secret_name", "type"]
    );
    assert_eq!(
        created["auth"],
        json!({
            "type": "environment_variable",
            "secret_name": "SERVICE_TOKEN",
            "networking": {"type": "limited", "allowed_hosts": ["10.0.0.7", "api.example.test"]}
        })
    );
    assert!(created["created_at"].is_i64());
    assert!(created["updated_at"].is_i64());
    assert!(created["updated_at"].as_i64() >= created["created_at"].as_i64());
    assert!(!created.to_string().contains(secret));

    let uri = format!("/v1/vaults/{vault_id}/credentials/{}", id_of(&created));
    let got = call(&harness.router, Method::GET, &uri, None).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.json, created);

    let listed = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{vault_id}/credentials"),
        None,
    )
    .await;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.json["object"], json!("list"));
    assert_eq!(data_ids(&listed), vec![id_of(&created)]);

    let updated = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({"metadata": {"team": "blue"}})),
    )
    .await;
    assert_eq!(updated.status, StatusCode::OK);
    assert_eq!(updated.json["metadata"], json!({"team": "blue"}));
    assert_eq!(updated.json["auth"], created["auth"]);

    let rotated_secret = "canary-secret-two-0b1d2e";
    let rotated = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({
            "auth": {"type": "environment_variable", "secret_value": rotated_secret}
        })),
    )
    .await;
    assert_eq!(rotated.status, StatusCode::OK);
    assert_eq!(rotated.json["auth"], created["auth"]);
    assert!(rotated.json["updated_at"].as_i64() >= updated.json["updated_at"].as_i64());
    assert!(!rotated.text.contains(rotated_secret));

    // 空对象是 no-op：时间不前进，投影不变。
    let noop = call(&harness.router, Method::POST, &uri, Some(json!({}))).await;
    assert_eq!(noop.status, StatusCode::OK);
    assert_eq!(noop.json, rotated.json);

    for body in [
        json!({"name": "renamed"}),
        json!({"vault_id": vault_id}),
        json!({"auth": {"type": "environment_variable", "secret_name": "OTHER", "secret_value": "x"}}),
    ] {
        let reply = call(&harness.router, Method::POST, &uri, Some(body)).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
        assert_eq!(reply.error_code(), "unknown_field");
    }

    let deleted = call(&harness.router, Method::DELETE, &uri, None).await;
    assert_eq!(deleted.status, StatusCode::OK);
    assert_eq!(
        deleted.json,
        json!({"id": id_of(&created), "deleted": true, "object": "vault.credential.deleted"})
    );
    let gone = call(&harness.router, Method::GET, &uri, None).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    assert_eq!(gone.error_code(), "unknown_credential");
    assert_eq!(gone.error_param(), Some("credential_id"));
    let again = call(&harness.router, Method::DELETE, &uri, None).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    assert_eq!(again.error_code(), "unknown_credential");
}

#[tokio::test]
async fn deleting_a_vault_cascades_its_credentials() {
    let harness = harness();
    let vault = create_vault(&harness, None).await;
    let vault_id = id_of(&vault);
    let credential = create_credential(
        &harness,
        &vault_id,
        json!({
            "name": "key",
            "auth": {
                "type": "environment_variable",
                "secret_name": "SERVICE_TOKEN",
                "secret_value": "canary-cascade-42",
                "networking": {"type": "unrestricted"}
            }
        }),
    )
    .await;
    let credential_uri = format!("/v1/vaults/{vault_id}/credentials/{}", id_of(&credential));

    let deleted = call(
        &harness.router,
        Method::DELETE,
        &format!("/v1/vaults/{vault_id}"),
        None,
    )
    .await;
    assert_eq!(deleted.status, StatusCode::OK);
    assert_eq!(
        deleted.json,
        json!({"id": vault_id, "deleted": true, "object": "vault.deleted"})
    );

    let vault_gone = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{vault_id}"),
        None,
    )
    .await;
    assert_eq!(vault_gone.status, StatusCode::NOT_FOUND);
    assert_eq!(vault_gone.error_code(), "unknown_vault");
    assert_eq!(vault_gone.error_param(), Some("vault_id"));
    // 嵌套操作先核父资源。
    let credential_gone = call(&harness.router, Method::GET, &credential_uri, None).await;
    assert_eq!(credential_gone.status, StatusCode::NOT_FOUND);
    assert_eq!(credential_gone.error_code(), "unknown_vault");
    let listed = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{vault_id}/credentials"),
        None,
    )
    .await;
    assert_eq!(listed.status, StatusCode::NOT_FOUND);
    let repeated = call(
        &harness.router,
        Method::DELETE,
        &format!("/v1/vaults/{vault_id}"),
        None,
    )
    .await;
    assert_eq!(repeated.status, StatusCode::NOT_FOUND);
    assert_eq!(repeated.error_code(), "unknown_vault");
    let list = call(&harness.router, Method::GET, "/v1/vaults", None).await;
    assert_eq!(list.json["data"], json!([]));
}

#[tokio::test]
async fn deferred_auth_types_are_422_and_never_stored() {
    let harness = harness();
    let vault = create_vault(&harness, None).await;
    let vault_id = id_of(&vault);
    let list_uri = format!("/v1/vaults/{vault_id}/credentials");

    for auth in [
        json!({
            "type": "static_bearer",
            "mcp_server_url": "https://mcp.example.test/mcp",
            "token": "canary-bearer-token"
        }),
        json!({
            "type": "mcp_oauth",
            "mcp_server_url": "https://mcp.example.test/mcp",
            "access_token": "canary-access-token",
            "refresh": {
                "token_endpoint": "https://auth.example.test/token",
                "client_id": "client",
                "refresh_token": "canary-refresh-token",
                "token_endpoint_auth": {"type": "none"}
            }
        }),
    ] {
        let reply = call(
            &harness.router,
            Method::POST,
            &list_uri,
            Some(json!({"name": "mcp", "auth": auth})),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text
        );
        assert_eq!(reply.error_code(), "unsupported_credential_auth");
        assert_eq!(reply.error_param(), Some("auth.type"));
        assert_eq!(reply.error_type(), "invalid_request_error");
        assert!(!reply.text.contains("canary"));
    }
    let listed = call(&harness.router, Method::GET, &list_uri, None).await;
    assert_eq!(listed.json["data"], json!([]));

    let unknown = call(
        &harness.router,
        Method::POST,
        &list_uri,
        Some(json!({
            "name": "x",
            "auth": {"type": "service_account", "secret_value": "canary"}
        })),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert_eq!(unknown.error_code(), "invalid_input");
    assert_eq!(unknown.error_param(), Some("auth.type"));

    // 已存在的 environment_variable credential 也不能借轮换切换类型。
    let credential = create_credential(
        &harness,
        &vault_id,
        json!({
            "name": "key",
            "auth": {
                "type": "environment_variable",
                "secret_name": "SERVICE_TOKEN",
                "secret_value": "canary-rotate-77",
                "networking": {"type": "limited", "allowed_hosts": ["api.example.test"]}
            }
        }),
    )
    .await;
    let rotate = call(
        &harness.router,
        Method::POST,
        &format!("/v1/vaults/{vault_id}/credentials/{}", id_of(&credential)),
        Some(json!({"auth": {"type": "static_bearer", "token": "canary"}})),
    )
    .await;
    assert_eq!(rotate.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(rotate.error_code(), "unsupported_credential_auth");
    let listed = call(&harness.router, Method::GET, &list_uri, None).await;
    assert_eq!(listed.json["data"][0]["auth"], credential["auth"]);
}

#[tokio::test]
async fn vault_routes_require_bearer_beta_and_contract() {
    let harness = harness();

    let unauthorized = send(
        &harness.router,
        Method::GET,
        "/v1/vaults",
        Body::empty(),
        &[BETA],
    )
    .await;
    assert_eq!(unauthorized.status, StatusCode::UNAUTHORIZED);
    assert_eq!(unauthorized.header("www-authenticate"), Some("Bearer"));
    assert_eq!(unauthorized.error_type(), "authentication_error");
    assert_eq!(unauthorized.error_code(), "unauthorized");
    assert_eq!(unauthorized.header("cache-control"), Some("no-store"));

    // 缺 Bearer 优先于错误 beta。
    let precedence = send(
        &harness.router,
        Method::GET,
        "/v1/vaults",
        Body::empty(),
        &[("openai-beta", "agents=v2")],
    )
    .await;
    assert_eq!(precedence.status, StatusCode::UNAUTHORIZED);

    for headers in [
        vec![AUTH],
        vec![AUTH, ("openai-beta", "agents=v2")],
        vec![AUTH, BETA, BETA],
    ] {
        let reply = send(
            &harness.router,
            Method::GET,
            "/v1/vaults",
            Body::empty(),
            &headers,
        )
        .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
        assert_eq!(reply.error_code(), "unsupported_beta");
        assert_eq!(reply.error_type(), "invalid_request_error");
    }

    let contract = send(
        &harness.router,
        Method::GET,
        "/v1/vaults",
        Body::empty(),
        &[AUTH, BETA, ("x-peri-swarm-expect", "1")],
    )
    .await;
    assert_eq!(contract.status, StatusCode::CONFLICT);
    assert_eq!(contract.error_code(), "unsupported_contract");
    assert!(!contract.text.contains("received"));
    assert!(!contract.text.contains("1"));

    let current = send(
        &harness.router,
        Method::GET,
        "/v1/vaults",
        Body::empty(),
        &[AUTH, BETA, ("x-peri-swarm-expect", "2")],
    )
    .await;
    assert_eq!(current.status, StatusCode::OK, "{}", current.text);

    // 旧 Agents 请求的 beta 缺省行为不变。
    let legacy = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions",
        Body::empty(),
        &[AUTH],
    )
    .await;
    assert_eq!(legacy.status, StatusCode::OK);
}

#[tokio::test]
async fn methods_media_types_and_request_limits_fail_with_fixed_envelopes() {
    let harness = harness();
    let vault = create_vault(&harness, None).await;
    let vault_id = id_of(&vault);

    let put = send(
        &harness.router,
        Method::PUT,
        "/v1/vaults",
        Body::empty(),
        &[AUTH, BETA],
    )
    .await;
    assert_eq!(put.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(put.error_code(), "method_not_allowed");
    let patch = send(
        &harness.router,
        Method::PATCH,
        &format!("/v1/vaults/{vault_id}"),
        Body::empty(),
        &[AUTH, BETA],
    )
    .await;
    assert_eq!(patch.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(patch.header("cache-control"), Some("no-store"));

    let media = send(
        &harness.router,
        Method::POST,
        "/v1/vaults",
        Body::from("{}"),
        &[AUTH, BETA, ("content-type", "text/plain")],
    )
    .await;
    assert_eq!(media.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(media.error_code(), "unsupported_media_type");
    assert_eq!(media.error_param(), Some("content-type"));

    let broken = send(
        &harness.router,
        Method::POST,
        "/v1/vaults",
        Body::from("{"),
        &[AUTH, BETA, ("content-type", "application/json")],
    )
    .await;
    assert_eq!(broken.status, StatusCode::BAD_REQUEST);
    assert_eq!(broken.error_code(), "invalid_input");
    assert!(!broken.text.contains("EOF"));
    let array = send(
        &harness.router,
        Method::POST,
        "/v1/vaults",
        Body::from("[]"),
        &[AUTH, BETA, ("content-type", "application/json")],
    )
    .await;
    assert_eq!(array.status, StatusCode::BAD_REQUEST);
    assert_eq!(array.error_code(), "invalid_input");

    let missing = call(
        &harness.router,
        Method::POST,
        &format!("/v1/vaults/{vault_id}/credentials"),
        None,
    )
    .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing.error_code(), "invalid_input");

    let oversized = format!("{{\"name\":\"{}\"}}", "a".repeat(300 * 1024));
    let too_large = send(
        &harness.router,
        Method::POST,
        "/v1/vaults",
        Body::from(oversized),
        &[AUTH, BETA, ("content-type", "application/json")],
    )
    .await;
    assert_eq!(too_large.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(too_large.error_code(), "body_too_large");
    assert_eq!(too_large.error_type(), "invalid_request_error");

    let long_query = format!("/v1/vaults?after={}", "a".repeat(17 * 1024));
    let target = call(&harness.router, Method::GET, &long_query, None).await;
    assert_eq!(target.status, StatusCode::URI_TOO_LONG);
    assert_eq!(target.error_code(), "query_too_large");

    // 不提供 `/v1/agents/vaults` alias。
    let alias = call(&harness.router, Method::GET, "/v1/agents/vaults", None).await;
    assert_eq!(alias.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn secret_values_never_appear_in_any_response() {
    let harness = harness();
    let vault = create_vault(&harness, Some(json!({"metadata": {"team": "red"}}))).await;
    let vault_id = id_of(&vault);
    let first = "canary-secret-alpha-91c2";
    let second = "canary-secret-beta-77e4";
    let credential = create_credential(
        &harness,
        &vault_id,
        json!({
            "name": "key",
            "auth": {
                "type": "environment_variable",
                "secret_name": "SERVICE_TOKEN",
                "secret_value": first,
                "networking": {"type": "limited", "allowed_hosts": ["api.example.test"]}
            }
        }),
    )
    .await;
    let credential_uri = format!("/v1/vaults/{vault_id}/credentials/{}", id_of(&credential));

    let mut replies = Vec::new();
    replies.push(call(&harness.router, Method::GET, "/v1/vaults", None).await);
    replies.push(
        call(
            &harness.router,
            Method::GET,
            &format!("/v1/vaults/{vault_id}"),
            None,
        )
        .await,
    );
    replies.push(
        call(
            &harness.router,
            Method::GET,
            &format!("/v1/vaults/{vault_id}/credentials"),
            None,
        )
        .await,
    );
    replies.push(call(&harness.router, Method::GET, &credential_uri, None).await);
    replies.push(
        call(
            &harness.router,
            Method::POST,
            &credential_uri,
            Some(json!({
                "metadata": {"team": "blue"},
                "auth": {"type": "environment_variable", "secret_value": second}
            })),
        )
        .await,
    );
    replies.push(
        call(
            &harness.router,
            Method::POST,
            &format!("/v1/vaults/{vault_id}/credentials"),
            Some(json!({"name": "bad", "auth": {"type": "static_bearer", "token": first}})),
        )
        .await,
    );
    replies.push(
        call(
            &harness.router,
            Method::GET,
            &format!("/v1/vaults/{vault_id}/credentials/cred_00000000-0000-7000-8000-000000000000"),
            None,
        )
        .await,
    );
    for reply in &replies {
        assert!(!reply.text.contains(first), "{}", reply.text);
        assert!(!reply.text.contains(second), "{}", reply.text);
        for field in [
            "secret_value",
            "token",
            "access_token",
            "refresh_token",
            "client_secret",
            "nonce",
            "ciphertext",
            "secret_revision",
            "status",
        ] {
            assert!(
                !reply.text.contains(field),
                "response leaked `{field}`: {}",
                reply.text
            );
        }
    }
}

#[tokio::test]
async fn credential_lists_page_and_reject_cross_vault_access() {
    let harness = harness();
    let vault = create_vault(&harness, None).await;
    let other = create_vault(&harness, None).await;
    let vault_id = id_of(&vault);
    let auth = json!({
        "type": "environment_variable",
        "secret_name": "SERVICE_TOKEN",
        "secret_value": "canary-list-55",
        "networking": {"type": "unrestricted"}
    });
    let mut ids = Vec::new();
    for name in ["one", "two"] {
        let body = json!({"name": name, "metadata": {"role": name}, "auth": auth});
        ids.push(id_of(&create_credential(&harness, &vault_id, body).await));
    }
    ids.sort();

    let first = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{vault_id}/credentials?limit=1"),
        None,
    )
    .await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.json["has_more"], json!(true));
    assert_eq!(first.json["first_id"], first.json["data"][0]["id"]);
    let last = first.json["last_id"].as_str().expect("last").to_owned();
    let second = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{vault_id}/credentials?limit=1&after={last}"),
        None,
    )
    .await;
    assert_eq!(second.json["has_more"], json!(false));
    let mut seen = data_ids(&first);
    seen.extend(data_ids(&second));
    seen.sort();
    assert_eq!(seen, ids);

    let filtered = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{vault_id}/credentials?metadata%5Brole%5D=two"),
        None,
    )
    .await;
    assert_eq!(data_ids(&filtered).len(), 1);
    assert_eq!(filtered.json["data"][0]["name"], json!("two"));

    let archived = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{vault_id}/credentials?status=archived"),
        None,
    )
    .await;
    assert_eq!(archived.json["data"], json!([]));

    let cross = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{}/credentials/{}", id_of(&other), ids[0]),
        None,
    )
    .await;
    assert_eq!(cross.status, StatusCode::NOT_FOUND);
    assert_eq!(cross.error_code(), "unknown_credential");
}

#[tokio::test]
async fn credential_validation_reports_fixed_field_paths() {
    let harness = harness();
    let vault = create_vault(&harness, None).await;
    let vault_id = id_of(&vault);
    let uri = format!("/v1/vaults/{vault_id}/credentials");
    let auth = |patch: Value| {
        let mut base = json!({
            "type": "environment_variable",
            "secret_name": "SERVICE_TOKEN",
            "secret_value": "canary-valid-11",
            "networking": {"type": "limited", "allowed_hosts": ["api.example.test"]}
        });
        for (key, value) in patch.as_object().expect("patch") {
            base[key] = value.clone();
        }
        base
    };
    let cases = [
        (json!({"name": "   ", "auth": auth(json!({}))}), "name"),
        (
            json!({"name": "a".repeat(257), "auth": auth(json!({}))}),
            "name",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"secret_name": "1BAD"}))}),
            "auth.secret_name",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"secret_name": "CODEX_TOKEN"}))}),
            "auth.secret_name",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"secret_value": "bad\nvalue"}))}),
            "auth.secret_value",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"networking": {"type": "limited", "allowed_hosts": []}}))}),
            "auth.networking.allowed_hosts",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"networking": {"type": "limited", "allowed_hosts": ["https://api.example.test"]}}))}),
            "auth.networking.allowed_hosts",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"networking": {"type": "limited", "allowed_hosts": ["API.example.test", "api.example.test"]}}))}),
            "auth.networking.allowed_hosts",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"networking": {"type": "limited", "allowed_hosts": ["*.example.test"]}}))}),
            "auth.networking.allowed_hosts",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"networking": {"type": "limited", "allowed_hosts": ["::1"]}}))}),
            "auth.networking.allowed_hosts",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"networking": {"type": "bogus"}}))}),
            "auth.networking.type",
        ),
        (
            json!({"name": "x", "auth": auth(json!({"networking": {"type": "unrestricted", "allowed_hosts": ["api.example.test"]}}))}),
            "auth.networking",
        ),
        (
            json!({"name": "x", "metadata": {"k": 7}, "auth": auth(json!({}))}),
            "metadata",
        ),
    ];
    for (body, param) in cases {
        let reply = call(&harness.router, Method::POST, &uri, Some(body)).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
        assert_eq!(reply.error_code(), "invalid_input", "{}", reply.text);
        assert_eq!(reply.error_param(), Some(param), "{}", reply.text);
    }

    // auth 内的未知键也是 unknown_field；param 固定为 auth，不回显键名。
    let extra_auth_key = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({"name": "x", "auth": {"type": "environment_variable", "secret_name": "A", "secret_value": "canary", "networking": {"type": "unrestricted"}, "extra": 1}})),
    )
    .await;
    assert_eq!(extra_auth_key.status, StatusCode::BAD_REQUEST);
    assert_eq!(extra_auth_key.error_code(), "unknown_field");
    assert_eq!(extra_auth_key.error_param(), Some("auth"));
    assert!(!extra_auth_key.text.contains("extra"));

    let mut many = serde_json::Map::new();
    for index in 0..17 {
        many.insert(format!("k{index}"), json!("v"));
    }
    let too_many = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({"name": "x", "metadata": many, "auth": auth(json!({}))})),
    )
    .await;
    assert_eq!(too_many.status, StatusCode::BAD_REQUEST);
    assert_eq!(too_many.error_param(), Some("metadata"));

    let missing_auth = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(missing_auth.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing_auth.error_param(), Some("auth"));

    let empty_vault_name = call(
        &harness.router,
        Method::POST,
        "/v1/vaults",
        Some(json!({"name": "a".repeat(257)})),
    )
    .await;
    assert_eq!(empty_vault_name.status, StatusCode::BAD_REQUEST);
    assert_eq!(empty_vault_name.error_param(), Some("name"));
}

#[tokio::test]
async fn disabled_vaults_fail_closed_with_503() {
    let without_service = harness_with(None);
    let reply = call(&without_service.router, Method::GET, "/v1/vaults", None).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.error_code(), "vaults_disabled");
    assert_eq!(reply.error_type(), "api_error");
    assert_eq!(reply.header("cache-control"), Some("no-store"));

    let without_key = harness_with(Some(vault_service(false)));
    let create = call(
        &without_key.router,
        Method::POST,
        "/v1/vaults",
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(create.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(create.error_code(), "vaults_disabled");
}
