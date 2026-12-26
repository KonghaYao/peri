//! End-to-end HTTP contracts for the two SDK store collections. Session
//! commands and registry access share one backing store, as in production.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

mod dreaming;

const KEY: &str = "test-deployment-key";
const HISTORY: &str = "/v1/agents/history_stores";
const MEMORY: &str = "/v1/agents/memory_stores";
const SESSIONS: &str = "/v1/agents/sessions";

struct Api {
    router: Router,
    _workspace: TempDir,
}

impl Api {
    fn new(with_registry: bool) -> Self {
        let workspace = tempfile::tempdir().unwrap();
        let env = HashMap::from([
            (API_KEY_ENV, KEY.to_owned()),
            (WORKSPACE_ROOT_ENV, workspace.path().display().to_string()),
        ]);
        let config = SwarmConfig::from_env_map(|key| env.get(key).cloned()).unwrap();
        let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
        let service = InMemorySwarmService::new(Arc::clone(&store), ServiceConfig::default());
        let mut state = AppState::new(Arc::new(service), Arc::new(config));
        if with_registry {
            state = state.with_registry(store);
        }
        Self {
            router: build_router(state),
            _workspace: workspace,
        }
    }

    async fn call(&self, method: Method, uri: &str, body: Value, expected: StatusCode) -> Value {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("openai-beta", "agents=v1")
            .header("authorization", format!("Bearer {KEY}"));
        let raw = if body.is_null() {
            Body::empty()
        } else {
            builder = builder.header("content-type", "application/json");
            Body::from(body.to_string())
        };
        let response = self
            .router
            .clone()
            .oneshot(builder.body(raw).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).expect("JSON response");
        assert_eq!(status, expected, "{uri} -> {value}");
        if status.is_client_error() || status.is_server_error() {
            assert!(value["error"]["code"].is_string(), "{value}");
        }
        value
    }

    async fn get(&self, uri: &str) -> Value {
        self.call(Method::GET, uri, Value::Null, StatusCode::OK)
            .await
    }

    async fn create(&self, uri: &str, body: Value) -> Value {
        self.call(Method::POST, uri, body, StatusCode::CREATED)
            .await
    }

    async fn update(&self, uri: &str, body: Value) -> Value {
        self.call(Method::POST, uri, body, StatusCode::OK).await
    }

    async fn store(&self, base: &str) -> String {
        let saved = self.create(base, json!({})).await;
        format!("{base}/{}", id(&saved))
    }
}

fn id(resource: &Value) -> &str {
    resource["id"].as_str().expect("public resource id")
}

#[tokio::test]
async fn store_crud_preserves_sdk_field_shapes_and_kind_boundaries() {
    let api = Api::new(true);
    for (base, prefix, other) in [
        (HISTORY, "histstore_", MEMORY),
        (MEMORY, "memstore_", HISTORY),
    ] {
        let saved = api.create(base, json!({})).await;
        assert!(id(&saved).starts_with(prefix));
        assert!(saved["created_at"].as_i64().unwrap() > 0);
        assert_eq!(
            saved,
            json!({
                "id": id(&saved), "created_at": saved["created_at"], "name": null, "metadata": null
            })
        );
        let uri = format!("{base}/{}", id(&saved));
        let foreign = format!("{other}/{}", id(&saved));
        api.call(Method::GET, &foreign, Value::Null, StatusCode::NOT_FOUND)
            .await;
        api.call(
            Method::POST,
            &foreign,
            json!({"name":"bad"}),
            StatusCode::NOT_FOUND,
        )
        .await;
        let updated = api
            .update(&uri, json!({"name":"研发", "metadata":{"team":"a"}}))
            .await;
        assert_eq!(updated["name"], "研发");
        assert_eq!(updated["metadata"], json!({"team":"a"}));
        assert_eq!(updated["created_at"], saved["created_at"]);
        assert_eq!(api.get(&uri).await, updated);
        assert_eq!(api.update(&uri, json!({})).await, updated);
        let cleared = api.update(&uri, json!({"metadata":{}})).await;
        assert_eq!(cleared["metadata"], json!({}));
        assert_eq!(cleared["name"], updated["name"]);
        let listed = api.get(base).await;
        assert_eq!(
            listed,
            json!({"object":"page","data":[cleared],"has_more":false,"next":null})
        );
        if base == MEMORY {
            api.call(
                Method::DELETE,
                &uri,
                Value::Null,
                StatusCode::METHOD_NOT_ALLOWED,
            )
            .await;
            api.call(Method::DELETE, &foreign, Value::Null, StatusCode::NOT_FOUND)
                .await;
            assert_eq!(api.get(&uri).await, cleared);
        }
    }
}

#[tokio::test]
async fn store_tokens_advance_exclusively_and_are_collection_scoped() {
    let api = Api::new(true);
    for (base, other) in [(HISTORY, MEMORY), (MEMORY, HISTORY)] {
        let a = api.create(base, json!({"name":"one"})).await;
        let b = api.create(base, json!({"name":"two"})).await;
        let page = api.get(&format!("{base}?limit=1")).await;
        assert_eq!(page["object"], "page");
        assert_eq!(page["has_more"], true);
        assert_eq!(page["data"].as_array().unwrap().len(), 1);
        let first = &page["data"][0];
        let remaining = if first == &a {
            &b
        } else {
            assert_eq!(first, &b);
            &a
        };
        let token = page["next"].as_str().expect("next token");
        assert_ne!(token, id(first));
        let last = api.get(&format!("{base}?page={token}&limit=1")).await;
        assert_eq!(
            last,
            json!({"object":"page","data":[remaining],"has_more":false,"next":null})
        );
        api.call(
            Method::GET,
            &format!("{other}?page={token}"),
            Value::Null,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
}

#[tokio::test]
async fn explicit_enrollment_and_store_delete_do_not_copy_or_delete_sessions() {
    let api = Api::new(true);
    let store = api.store(HISTORY).await;
    let other = api.store(HISTORY).await;
    let members = format!("{store}/sessions");
    let empty = json!({"object":"page","data":[],"has_more":false,"next":null});
    assert_eq!(api.get(&members).await, empty);
    api.call(
        Method::POST,
        &members,
        json!({"session_id":"missing"}),
        StatusCode::NOT_FOUND,
    )
    .await;
    for name in ["one", "two", "private"] {
        api.create(
            SESSIONS,
            json!({"logicalId":name, "metadata":{"test":name}}),
        )
        .await;
    }
    for name in ["one", "two", "one"] {
        let actual = api.update(&members, json!({"session_id":name})).await;
        assert_eq!(actual, api.get(&format!("{SESSIONS}/{name}")).await);
    }
    let first = api.get(&format!("{members}?limit=1")).await;
    assert_eq!(first["has_more"], true);
    let token = first["next"].as_str().unwrap();
    api.call(
        Method::GET,
        &format!("{other}/sessions?page={token}"),
        Value::Null,
        StatusCode::BAD_REQUEST,
    )
    .await;
    let second = api.get(&format!("{members}?limit=1&page={token}")).await;
    assert_eq!(second["has_more"], false);
    assert!(second["next"].is_null());
    let mut ids = Vec::new();
    for page in [&first, &second] {
        assert_eq!(page["data"].as_array().unwrap().len(), 1);
        let session = &page["data"][0];
        ids.push(id(session));
        assert_eq!(
            session,
            &api.get(&format!("{SESSIONS}/{}", id(session))).await
        );
    }
    ids.sort_unstable();
    assert_eq!(ids, ["one", "two"]);
    api.call(
        Method::DELETE,
        &format!("{SESSIONS}/one"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    api.create(SESSIONS, json!({"logicalId":"one"})).await;
    let after_recreate = api.get(&members).await;
    assert_eq!(after_recreate["data"].as_array().unwrap().len(), 1);
    assert_eq!(after_recreate["data"][0]["id"], "two");
    let response = api
        .call(Method::DELETE, &store, Value::Null, StatusCode::OK)
        .await;
    assert_eq!(
        response,
        json!({"id":store.rsplit('/').next().unwrap(),"deleted":true})
    );
    for uri in [&store, &members] {
        api.call(Method::GET, uri, Value::Null, StatusCode::NOT_FOUND)
            .await;
    }
    assert_eq!(
        api.get(&format!("{SESSIONS}/two")).await["metadata"]["test"],
        "two"
    );
}

#[tokio::test]
async fn note_content_stays_out_of_lists_and_revisions_guard_writes() {
    let api = Api::new(true);
    let notes = format!("{}/notes", api.store(MEMORY).await);
    let other = format!("{}/notes", api.store(MEMORY).await);
    let empty = json!({"object":"list","data":[],"first_id":null,"last_id":null,"has_more":false});
    assert_eq!(api.get(&notes).await, empty);
    let input = json!({"path":"travel/会话.md", "content":"private text"});
    let saved = api.create(&notes, input.clone()).await;
    assert!(id(&saved).starts_with("note_"));
    assert_eq!(saved["content"], input["content"]);
    assert_eq!(saved["path"], input["path"]);
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["created_at"], saved["updated_at"]);
    let uri = format!("{notes}/{}", id(&saved));
    assert_eq!(api.get(&uri).await, saved);
    let conflict = api
        .call(Method::POST, &notes, input.clone(), StatusCode::CONFLICT)
        .await;
    assert!(!conflict.to_string().contains("private text"));
    api.create(&other, input).await;
    let foreign = format!("{other}/{}", id(&saved));
    api.call(Method::GET, &foreign, Value::Null, StatusCode::NOT_FOUND)
        .await;
    let change = json!({"expected_revision":1, "content":"新内容"});
    api.call(
        Method::POST,
        &foreign,
        change.clone(),
        StatusCode::NOT_FOUND,
    )
    .await;
    api.call(
        Method::DELETE,
        &format!("{foreign}?expected_revision=1"),
        Value::Null,
        StatusCode::NOT_FOUND,
    )
    .await;
    let updated = api.update(&uri, change.clone()).await;
    assert_eq!(updated["content"], "新内容");
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["created_at"], saved["created_at"]);
    assert_eq!(updated["path"], saved["path"]);
    api.call(Method::POST, &uri, change, StatusCode::CONFLICT)
        .await;
    api.call(
        Method::DELETE,
        &format!("{uri}?expected_revision=1"),
        Value::Null,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(api.get(&uri).await, updated);
    let mut meta = updated.clone();
    meta.as_object_mut().unwrap().remove("content");
    let list = api.get(&notes).await;
    assert_eq!(
        list,
        json!({
            "object":"list", "data":[meta], "first_id":id(&saved), "last_id":id(&saved), "has_more":false
        })
    );
    let deleted = api
        .call(
            Method::DELETE,
            &format!("{uri}?expected_revision=2"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(deleted, json!({"id":id(&saved),"deleted":true}));
    api.call(Method::GET, &uri, Value::Null, StatusCode::NOT_FOUND)
        .await;
    assert_eq!(api.get(&notes).await, empty);
}

#[tokio::test]
async fn notes_use_public_after_not_store_page_tokens() {
    let api = Api::new(true);
    let notes = format!("{}/notes", api.store(MEMORY).await);
    let mut created = Vec::new();
    for path in ["one", "two", "three"] {
        let saved = api.create(&notes, json!({"path":path,"content":""})).await;
        created.push(id(&saved).to_owned());
    }
    created.sort_unstable_by(|a, b| b.cmp(a));
    let page = api.get(&format!("{notes}?limit=2")).await;
    assert_eq!(page["first_id"], created[0]);
    assert_eq!(page["last_id"], created[1]);
    assert_eq!(page["has_more"], true);
    let next = api
        .get(&format!("{notes}?after={}&limit=2", created[1]))
        .await;
    assert_eq!(next["first_id"], created[2]);
    assert_eq!(next["last_id"], created[2]);
    assert_eq!(next["has_more"], false);
    assert!(next["data"][0].get("content").is_none());
}

#[tokio::test]
async fn malformed_fields_and_cursors_fail_closed_without_echoing_contents() {
    let api = Api::new(true);
    for (body, field) in [
        (json!({"name":null}), "name"),
        (json!({"name":"bad\0name"}), "name"),
        (json!({"name":"x".repeat(257)}), "name"),
        (json!({"metadata":null}), "metadata"),
        (json!({"metadata":{"secret":true}}), "metadata.secret"),
        (
            json!({"metadata":{"secret":"private-text\0"}}),
            "metadata.secret",
        ),
        (json!({"kind":"memory"}), "kind"),
    ] {
        let error = api
            .call(Method::POST, HISTORY, body, StatusCode::BAD_REQUEST)
            .await;
        assert_eq!(error["error"]["param"], field);
        assert!(!error.to_string().contains("private-text"));
    }
    assert_eq!(api.get(HISTORY).await["data"], json!([]));
    let notes = format!("{}/notes", api.store(MEMORY).await);
    for (body, field) in [
        (json!({"path":"x"}), "content"),
        (json!({"content":"private-text"}), "path"),
        (json!({"path":"bad\0","content":"private-text"}), "path"),
        (
            json!({"path":"x".repeat(2049),"content":"private-text"}),
            "path",
        ),
        (json!({"path":"x","content":"private-text\0"}), "content"),
        (
            json!({"path":"x","content":"x".repeat(1_048_577)}),
            "content",
        ),
        (
            json!({"path":"x","content":"private-text","revision":1}),
            "revision",
        ),
    ] {
        let error = api
            .call(Method::POST, &notes, body, StatusCode::BAD_REQUEST)
            .await;
        assert_eq!(error["error"]["param"], field);
        assert!(!error.to_string().contains("private-text"));
    }
    for suffix in [
        "limit=0",
        "limit=101",
        "limit=1&l%69mit=2",
        "unknown=1",
        "order=asc",
    ] {
        for base in [MEMORY, HISTORY, &notes] {
            api.call(
                Method::GET,
                &format!("{base}?{suffix}"),
                Value::Null,
                StatusCode::BAD_REQUEST,
            )
            .await;
        }
    }
    for uri in [
        format!("{HISTORY}?page=bad"),
        format!("{HISTORY}?after=abc"),
        format!("{MEMORY}?page=token&page=token"),
        format!("{notes}?page=abc"),
        format!("{notes}?after=a%00"),
    ] {
        api.call(Method::GET, &uri, Value::Null, StatusCode::BAD_REQUEST)
            .await;
    }
}

#[tokio::test]
async fn notes_only_accept_revision_in_the_correct_location() {
    let api = Api::new(true);
    let notes = format!("{}/notes", api.store(MEMORY).await);
    let note = api
        .create(&notes, json!({"path":"doc","content":"old"}))
        .await;
    let uri = format!("{notes}/{}", id(&note));
    for body in [
        json!({"content":"new"}),
        json!({"content":"new","expected_revision":"1"}),
        json!({"content":"new","expected_revision":-1}),
        json!({"content":"new","expected_revision":1.5}),
        json!({"content":"new","expected_revision":1,"path":"renamed"}),
        json!({"content":"new\0","expected_revision":1}),
    ] {
        api.call(Method::POST, &uri, body, StatusCode::BAD_REQUEST)
            .await;
    }
    for suffix in [
        "",
        "?expected_revision=-1",
        "?expected_revision=9223372036854775808",
        "?expected_revision=1&expected_revision=1",
        "?expected_revision=1&unknown=2",
    ] {
        api.call(
            Method::DELETE,
            &format!("{uri}{suffix}"),
            json!({"expected_revision":1}),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    api.call(
        Method::DELETE,
        &format!("{uri}?expected_revision=0"),
        Value::Null,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(api.get(&uri).await, note);
}

#[tokio::test]
async fn catalog_routes_require_auth_and_an_attached_registry() {
    let api = Api::new(false);
    for uri in [
        HISTORY,
        MEMORY,
        "/v1/agents/memory_stores/m/notes",
        "/v1/agents/history_stores/h/sessions",
    ] {
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let response = api.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let error = api
            .call(
                Method::GET,
                uri,
                Value::Null,
                StatusCode::SERVICE_UNAVAILABLE,
            )
            .await;
        assert_eq!(error["error"]["code"], "registry_unavailable");
    }
}
