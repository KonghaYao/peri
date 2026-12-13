//! 会话装配契约；只用 MemorySwarmStore、隔离 ACP host 和严格生命周期 fake。

mod agent_guard;
pub(crate) mod bridge;
mod recovery;

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use futures::StreamExt;
use peri_swarm::actor::reader::TurnOutcome;
use peri_swarm::actor::vault_mount::{VaultBridge, VaultRuntimeConfig};
use peri_swarm::actor::{AcpSwarmService, ActorServiceConfig, ItemLog};
use peri_swarm::config::{SwarmConfig, VaultConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{
    new_root_session_id, turn_id_for_item, EnvironmentKind, ErrorCode, EventCursor, InputKind,
    InputMode, InputSubmission, LogicalId, OfficialEvent, OfficialSession, SessionState,
    StreamEvent,
};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{
    CreateSessionCommand, InMemorySwarmService, ProductionSwarmService, ServiceConfig,
    SessionCommands, SubscriptionStream, SwarmService,
};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use peri_swarm::vaults::model::{
    CredentialPatch, EnvironmentVariableAuth, Networking, SecretValue,
};
use peri_swarm::vaults::session::VaultIds;
use peri_swarm::vaults::VaultService;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::broadcast;
use tower::ServiceExt;
use uuid::Uuid;
use zeroize::Zeroizing;

use self::bridge::{Event, Pause, StrictBridge};

const SESSIONS: &str = "/v1/agents/sessions";
const HOSTED: &str = "openai_hosted";
const UNAVAILABLE: ErrorCode = ErrorCode::VaultRuntimeUnavailable;

struct Fixture {
    workspace: TempDir,
    store: Arc<MemorySwarmStore>,
    bridge: Arc<StrictBridge>,
    actor: Arc<AcpSwarmService>,
    config: ActorServiceConfig,
    vaults: VaultService,
    router: Router,
    authorization: Zeroizing<String>,
}

impl Fixture {
    fn new() -> Self {
        let workspace = tempfile::tempdir().expect("创建隔离工作区");
        let bearer = Zeroizing::new(Uuid::now_v7().to_string());
        let http = SwarmConfig::from_env_map(|name| match name {
            API_KEY_ENV => Some(bearer.to_string()),
            WORKSPACE_ROOT_ENV => Some(workspace.path().to_string_lossy().into_owned()),
            _ => None,
        })
        .expect("构建隔离 HTTP 配置");
        let key = VaultConfig::from_env_map(&|name| match name {
            "PERI_SWARM_VAULTS_ENABLED" => Some("true".to_owned()),
            "PERI_SWARM_VAULT_KEY" => Some(random_value().to_string()),
            _ => None,
        })
        .expect("构建隔离 Vault 配置")
        .key()
        .cloned();
        assert!(key.is_some());
        let store = Arc::new(MemorySwarmStore::new());
        let bridge = Arc::new(StrictBridge::default());
        let config = ActorServiceConfig {
            settings_json: Some(json!({"config": {
                "active_alias": "sonnet",
                "providers": [{"id": "fixture", "type": "openai", "apiKey": Uuid::now_v7().to_string(), "baseUrl": "http://127.0.0.1:1/v1"}],
                "profiles": {"sonnet": {"provider": "fixture", "model": "fixture-model"}}
            }}).to_string()),
            session_store_path: Some(workspace.path().join("threads.db")),
            vaults: VaultRuntimeConfig::new(key.clone(), Some(bridge.clone())),
            ..ActorServiceConfig::cluster_closed()
        };
        let actor = Arc::new(AcpSwarmService::new(store.clone(), config.clone()));
        let served: Arc<dyn SwarmService> = Arc::new(ProductionSwarmService::with_commands(
            store.clone(),
            None,
            Arc::clone(&actor),
        ));
        let router = build_router(AppState::new(served, Arc::new(http)));
        let vaults = VaultService::new(store.clone(), key);
        Self {
            workspace,
            store,
            bridge,
            actor,
            config,
            vaults,
            router,
            authorization: Zeroizing::new(format!("Bearer {}", *bearer)),
        }
    }

    fn next_owner(&self) -> AcpSwarmService {
        AcpSwarmService::new(self.store.clone(), self.config.clone())
    }

    fn command(&self, id: &str, ids: VaultIds) -> CreateSessionCommand {
        CreateSessionCommand {
            logical_id: logical(id),
            cwd: self
                .workspace
                .path()
                .canonicalize()
                .expect("解析隔离工作区"),
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            metadata: Default::default(),
            prompt_cache_options: Default::default(),
            initial_input: None,
            initial_input_id: None,
            saved_agent: None,
            environment: EnvironmentKind::OpenAiHosted,
            environment_id: None,
            vault_ids: ids,
            vault_allowed_domains: None,
            root_session_id: None,
            defer_initial_turn: false,
        }
    }

    async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        self.router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", self.authorization.as_str())
                    .header("openai-beta", "agents=v1")
                    .header("content-type", "application/json")
                    .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
                    .expect("构建请求"),
            )
            .await
            .expect("执行本地路由")
    }

    async fn post(&self, path: &str, body: Value, status: StatusCode) -> Value {
        let response = self.request(Method::POST, path, Some(body)).await;
        json_response(response, status).await
    }

    async fn mount_generation(&self, id: &str) -> Option<i64> {
        self.store
            .swarm_vaults()
            .expect("Vault 存储")
            .get_mount(id)
            .await
            .expect("读取挂载")
            .map(|mount| mount.generation)
    }

    async fn vault(&self) -> String {
        self.vaults
            .create_vault(None, Default::default())
            .await
            .expect("创建 Vault")
            .id
    }

    async fn close_hosts(&self) {
        for report in self.actor.shutdown_all().await {
            assert!(report.complete, "测试宿主未退出");
        }
    }
}

fn random_value() -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .expect("生成临时测试材料");
    Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref()))
}

fn logical(id: &str) -> LogicalId {
    LogicalId::parse(id).expect("有效逻辑 ID")
}

fn user_input(mode: InputMode) -> InputSubmission {
    InputSubmission {
        input_id: Uuid::now_v7().to_string(),
        kind: InputKind::User,
        mode,
        text: Some("检查会话输入准入".to_owned()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

fn path(id: &str) -> String {
    format!("{SESSIONS}/{id}")
}

fn hosted(id: &str, ids: Value) -> Value {
    json!({"logicalId": id, "environment": {"type": HOSTED}, "vault_ids": ids})
}

async fn json_response(response: Response, status: StatusCode) -> Value {
    let actual = response.status();
    let body = to_bytes(response.into_body(), 128 * 1024)
        .await
        .expect("读取会话响应");
    let value: Value = serde_json::from_slice(&body).unwrap_or_else(|_| panic!("响应不是 JSON"));
    assert_eq!(
        actual,
        status,
        "响应错误码：{:?}",
        value["error"]["code"].as_str()
    );
    value
}

async fn first_sse(response: Response) -> OfficialEvent {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    tokio::time::timeout(Duration::from_secs(10), async move {
        let mut stream = response.into_body().into_data_stream();
        let mut first = Vec::new();
        while let Some(chunk) = stream.next().await {
            first.extend_from_slice(&chunk.expect("读取 SSE"));
            if let Some(end) = first.windows(2).position(|pair| pair == b"\n\n") {
                let frame = std::str::from_utf8(&first[..end]).expect("SSE 编码");
                let (name, data) = frame.lines().fold((None, None), |(name, data), line| {
                    (
                        line.strip_prefix("event: ").or(name),
                        line.strip_prefix("data: ").or(data),
                    )
                });
                let event: OfficialEvent = serde_json::from_str(data.expect("SSE 数据行"))
                    .unwrap_or_else(|_| panic!("SSE 数据不是官方事件"));
                assert_eq!(name, Some(event.event_type()));
                return event;
            }
        }
        panic!("缺少首个 SSE 事件")
    })
    .await
    .expect("SSE 超时")
}

#[tokio::test]
async fn closes_unbound_reservation_and_retries_with_one_root() {
    let fixture = Fixture::new();
    let id = "unbound-vault";
    let operation = Uuid::now_v7();
    let root = new_root_session_id();
    let env = format!("env_vlt_{}", Uuid::now_v7());
    fixture
        .bridge
        .reserve(operation, id, &env, &root)
        .await
        .expect("旧 owner 预留");
    let (old_operation, old) = fixture
        .bridge
        .reservation(id, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old_operation, operation);
    assert!(fixture.store.swarm_get_session(id).await.unwrap().is_none());

    let omitted = fixture.command(id, VaultIds::Keep);
    assert_eq!(
        fixture
            .actor
            .create_session(omitted)
            .await
            .expect_err("省略意图不得接管未绑定预留")
            .code(),
        UNAVAILABLE
    );
    assert_eq!(fixture.bridge.events(), vec![Event::Reserved(old.clone())]);

    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let created = fixture
        .actor
        .create_session(command.clone())
        .await
        .expect("关闭后重试");
    assert!(created.created);
    assert_eq!(created.session.root_session_id, root);
    let replay = fixture
        .actor
        .create_session(command)
        .await
        .expect("幂等重放");
    assert!(!replay.created);
    assert_eq!(replay.session.root_session_id, root);
    let (current_operation, current) = fixture
        .bridge
        .reservation(id, false)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(current_operation, old_operation);
    assert_ne!(current.logical_env_id, old.logical_env_id);
    assert_eq!(
        fixture.bridge.events(),
        vec![
            Event::Reserved(old.clone()),
            Event::Revoked(old.clone()),
            Event::Closed(old),
            Event::Reserved(current),
            Event::Started(1, Vec::new())
        ]
    );
    fixture.close_hosts().await;
}

#[tokio::test]
async fn late_commit_after_close_is_never_started_or_adopted() {
    let fixture = Fixture::new();
    let id = "late-vault";
    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let checked = fixture.bridge.pause(Pause::ReservationRead);
    let old = fixture.actor.clone();
    let old_command = command.clone();
    let old = tokio::spawn(async move { old.create_session(old_command).await });
    // 旧 owner 已读到活预留，但还没把 Creating/binding/mount 写入。
    checked.entered().await;
    let closed = fixture.bridge.pause(Pause::Closed);
    let replacement = fixture.next_owner();
    let retry = command.clone();
    let replacement = tokio::spawn(async move { replacement.create_session(retry).await });
    closed.entered().await;
    assert!(fixture.store.swarm_get_session(id).await.unwrap().is_none());

    let denied = fixture.bridge.pause(Pause::ReservationMissing);
    checked.resume();
    // 旧 owner 用已拿到的读结果完成真实持久化；提交后复核查到关闭。
    denied.entered().await;
    let late = fixture
        .store
        .swarm_get_session(id)
        .await
        .unwrap()
        .expect("迟到提交已可见");
    assert_eq!(late.state, SessionState::VaultCreating);
    assert_eq!(fixture.mount_generation(id).await, Some(1));
    closed.resume();
    assert_eq!(
        replacement
            .await
            .unwrap()
            .expect_err("对账不得采用迟到行")
            .code(),
        UNAVAILABLE
    );
    let isolated = fixture.store.swarm_get_session(id).await.unwrap().unwrap();
    assert_eq!(isolated.state, SessionState::Stopped);
    assert_eq!(isolated.root_session_id, late.root_session_id);
    denied.resume();
    assert_eq!(
        old.await
            .unwrap()
            .expect_err("已关闭的旧预留不得 start")
            .code(),
        UNAVAILABLE
    );

    let cold = fixture.next_owner();
    assert_eq!(
        cold.create_session(command.clone())
            .await
            .expect_err("不得幂等采用")
            .code(),
        UNAVAILABLE
    );
    assert_eq!(
        cold.create_session(CreateSessionCommand {
            vault_ids: VaultIds::Keep,
            ..command
        })
        .await
        .expect_err("省略挂载也不得采用")
        .code(),
        UNAVAILABLE
    );
    assert_eq!(
        cold.ensure_live(&logical(id))
            .await
            .expect_err("不得重新装配")
            .code(),
        UNAVAILABLE
    );
    let input = user_input(InputMode::Turn);
    assert_eq!(
        cold.accept_input(&logical(id), input.clone())
            .await
            .expect_err("不得受理新输入")
            .code(),
        UNAVAILABLE
    );
    assert!(fixture
        .store
        .swarm_get_input(id, &input.input_id)
        .await
        .unwrap()
        .is_none());
    assert!(
        matches!(&fixture.bridge.events()[..], [Event::Reserved(a), Event::Revoked(b), Event::Closed(c)] if a == b && a == c && a.root_session_id == late.root_session_id)
    );
    assert_eq!(
        cold.get_session(&logical(id))
            .await
            .unwrap()
            .root_session_id,
        late.root_session_id
    );
}

#[tokio::test]
async fn close_after_prepare_invalidates_the_in_flight_start() {
    let fixture = Fixture::new();
    let id = "stale-permit";
    let gate = fixture.bridge.pause(Pause::Start);
    let actor = fixture.actor.clone();
    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let old = tokio::spawn(async move { actor.create_session(command).await });
    gate.entered().await;
    let (operation, identity) = fixture
        .bridge
        .reservation(id, false)
        .await
        .unwrap()
        .unwrap();
    fixture
        .bridge
        .close_reservation(operation, &identity)
        .await
        .unwrap();
    gate.resume();
    assert_eq!(
        old.await.unwrap().expect_err("作废的许可不能启动").code(),
        UNAVAILABLE
    );
    assert_eq!(
        fixture
            .store
            .swarm_get_session(id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::Stopped
    );
    assert!(matches!(
        &fixture.bridge.events()[..],
        [
            Event::Reserved(_),
            Event::Revoked(_),
            Event::Closed(_),
            Event::StartDenied
        ]
    ));
    assert!(!fixture.actor.is_live(&logical(id)));
}

#[tokio::test]
async fn old_owner_cannot_admit_input_after_close() {
    let fixture = Fixture::new();
    let id = "stale-admission";
    fixture
        .actor
        .create_session(fixture.command(id, VaultIds::Replace(Vec::new())))
        .await
        .expect("启动原 owner");
    let input = user_input(InputMode::Turn);
    let held = fixture.bridge.pause(Pause::Hold);
    let old = fixture.actor.clone();
    let submission = input.clone();
    let old = tokio::spawn(async move { old.accept_input(&logical(id), submission).await });
    // close 在 hold 已处理、旧 owner 尚未收到应答时废止该 run。
    held.entered().await;
    let (operation, identity) = fixture
        .bridge
        .reservation(id, false)
        .await
        .unwrap()
        .unwrap();
    fixture
        .bridge
        .close_reservation(operation, &identity)
        .await
        .unwrap();
    held.resume();
    assert_eq!(
        old.await
            .unwrap()
            .expect_err("旧 hold 不再允许写收据")
            .code(),
        UNAVAILABLE
    );
    assert!(fixture
        .store
        .swarm_get_input(id, &input.input_id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(fixture.store.swarm_last_seq(id).await.unwrap(), 0);

    let after_close = user_input(InputMode::Turn);
    assert_eq!(
        fixture
            .actor
            .accept_input(&logical(id), after_close.clone())
            .await
            .expect_err("旧 owner 不得在关闭后受理新的输入")
            .code(),
        UNAVAILABLE
    );
    assert!(fixture
        .store
        .swarm_get_input(id, &after_close.input_id)
        .await
        .unwrap()
        .is_none());
    fixture.close_hosts().await;
}

#[tokio::test]
async fn session_vault_ids_create_and_update_preserve_presence_and_generation() {
    let fixture = Fixture::new();
    let id = "mount-fields";
    let a = fixture.vault().await;
    let b = fixture.vault().await;
    let mut ids = vec![b, a];
    ids.sort_unstable();

    for (name, field) in [
        ("none-omit", None),
        ("none-null", Some(Value::Null)),
        ("none-empty", Some(json!([]))),
    ] {
        let mut body = json!({"logicalId": name, "environment": {"type": "none"}});
        if let Some(value) = field {
            body["vault_ids"] = value;
        }
        let result = fixture.post(SESSIONS, body, StatusCode::CREATED).await;
        assert_eq!(result["environment"], json!({"type": "none"}));
        assert_eq!(result["vault_ids"], json!([]));
        assert_eq!(fixture.mount_generation(name).await, None);
    }
    let plain_hosted = fixture
        .post(
            SESSIONS,
            json!({"logicalId": "hosted-omit", "environment": {"type": HOSTED}}),
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    assert_eq!(
        plain_hosted["error"]["details"]["operation"],
        "sandbox_bridge_unconfigured"
    );
    assert!(
        fixture.bridge.events().is_empty(),
        "普通会话不经专用 bridge 分配环境"
    );

    for (name, field) in [("hosted-null", Value::Null), ("hosted-empty", json!([]))] {
        let value = fixture
            .post(SESSIONS, hosted(name, field), StatusCode::CREATED)
            .await;
        assert_eq!(value["vault_ids"], json!([]));
        assert!(value["environment"]["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("env_vlt_")));
        assert_eq!(fixture.mount_generation(name).await, Some(1));
    }

    let reverse: Vec<_> = ids.iter().rev().collect();
    let created = fixture
        .post(SESSIONS, hosted(id, json!(reverse)), StatusCode::CREATED)
        .await;
    assert_eq!(created["vault_ids"], json!(ids));
    let env = created["environment"].clone();
    let url = path(id);
    for (patch, expected, generation) in [
        (json!({"metadata":{"phase":"keep"}}), json!(ids), 1),
        (json!({"vault_ids":null}), json!([]), 2),
        (json!({"vault_ids":reverse}), json!(ids), 3),
        (json!({"vault_ids":[]}), json!([]), 4),
        (json!({"vault_ids":[]}), json!([]), 4),
    ] {
        let value = fixture.post(&url, patch, StatusCode::OK).await;
        assert_eq!(value["vault_ids"], expected);
        assert_eq!(value["environment"], env);
        assert_eq!(fixture.mount_generation(id).await, Some(generation));
    }
    fixture.close_hosts().await;
}

#[tokio::test]
async fn invalid_or_ineligible_vault_ids_do_not_reserve_or_change_mounts() {
    let fixture = Fixture::new();
    let id = "validation-vault";
    let mut ids = Vec::new();
    for _ in 0..16 {
        ids.push(fixture.vault().await);
    }
    let missing = format!("vault_{}", Uuid::now_v7());
    let mut too_many = ids.clone();
    too_many.push(missing.clone());
    let bad = [
        (
            json!([ids[0], ids[0]]),
            StatusCode::BAD_REQUEST,
            "invalid_input",
        ),
        (json!(too_many), StatusCode::BAD_REQUEST, "invalid_input"),
        (json!([missing]), StatusCode::NOT_FOUND, "unknown_vault"),
    ];
    for (field, status, code) in &bad {
        let value = fixture
            .post(SESSIONS, hosted(id, field.clone()), *status)
            .await;
        assert_eq!(value["error"]["code"], *code);
        assert!(fixture.store.swarm_get_session(id).await.unwrap().is_none());
    }
    for environment in [
        json!({"type":"none"}),
        json!({"type":"self_hosted"}),
        json!({"type":HOSTED,"environment_id":format!("env_{}", Uuid::now_v7())}),
    ] {
        let value = fixture
            .post(
                SESSIONS,
                json!({"logicalId":id,"environment":environment,"vault_ids":[ids[0]]}),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        assert_eq!(value["error"]["code"], "vault_requires_hosted_environment");
    }
    assert!(fixture.bridge.events().is_empty());
    let value = fixture
        .post(SESSIONS, hosted(id, json!(ids)), StatusCode::CREATED)
        .await;
    assert_eq!(value["vault_ids"].as_array().unwrap().len(), 16);
    let events = fixture.bridge.events();
    for (field, status, code) in bad {
        let value = fixture
            .post(&path(id), json!({"vault_ids":field}), status)
            .await;
        assert_eq!(value["error"]["code"], code);
    }
    assert_eq!(fixture.bridge.events(), events);
    assert_eq!(fixture.mount_generation(id).await, Some(1));
    fixture.close_hosts().await;
}

#[tokio::test]
async fn recovery_uses_pinned_value_and_delete_denies_new_input() {
    let fixture = Fixture::new();
    let id = "pinned-vault";
    let vault = fixture.vault().await;
    let initial = random_value();
    let credential = fixture
        .vaults
        .create_credential(
            &vault,
            "fixture".to_owned(),
            Default::default(),
            EnvironmentVariableAuth {
                secret_name: "FIXTURE_VALUE".to_owned(),
                networking: Networking::Limited {
                    allowed_hosts: vec!["api.example.com".to_owned()],
                },
                secret_value: SecretValue::new(initial.to_string()).expect("生成有效测试材料"),
            },
        )
        .await
        .expect("创建合成凭据");
    fixture.bridge.check_next_payload(initial.clone());
    let created = fixture
        .actor
        .create_session(fixture.command(id, VaultIds::Replace(vec![vault.clone()])))
        .await
        .expect("启动已封存挂载");
    assert!(fixture.bridge.payload_accepted());

    let next = random_value();
    fixture
        .vaults
        .update_credential(
            &vault,
            &credential.id,
            CredentialPatch {
                secret_value: Some(SecretValue::new(next.to_string()).expect("生成有效测试材料")),
                ..Default::default()
            },
        )
        .await
        .expect("轮换合成值");
    let (_, identity) = fixture
        .bridge
        .reservation(id, false)
        .await
        .unwrap()
        .unwrap();
    let mount = fixture
        .store
        .swarm_vaults()
        .unwrap()
        .get_mount(id)
        .await
        .unwrap()
        .unwrap();
    fixture
        .bridge
        .fence(&mount, &identity)
        .await
        .expect("模拟运行回收，保留 workspace");
    fixture.bridge.check_next_payload(initial);
    assert!(fixture
        .actor
        .ensure_live(&logical(id))
        .await
        .expect("恢复同代快照"));
    assert!(fixture.bridge.payload_accepted());
    assert_eq!(
        fixture
            .actor
            .get_session(&logical(id))
            .await
            .unwrap()
            .root_session_id,
        created.session.root_session_id
    );

    fixture.bridge.check_next_payload(next);
    // One executor serves one key (Mini's directory creates this one per
    // logicalId); the pinned host stays live in its own executor.
    let rotated = fixture.next_owner();
    rotated
        .create_session(fixture.command("rotated-vault", VaultIds::Replace(vec![vault.clone()])))
        .await
        .expect("新挂载使用轮换后的值");
    assert!(fixture.bridge.payload_accepted());
    let runs: Vec<_> = fixture
        .bridge
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Started(generation, revisions) => Some((generation, revisions)),
            _ => None,
        })
        .collect();
    assert_eq!(runs, vec![(1, vec![1]), (1, vec![1]), (1, vec![2])]);

    fixture
        .vaults
        .delete_credential(&vault, &credential.id)
        .await
        .expect("删除 pinned 凭据");
    for mode in [InputMode::Turn, InputMode::Steer] {
        let input = user_input(mode);
        assert_eq!(
            fixture
                .actor
                .accept_input(&logical(id), input.clone())
                .await
                .expect_err("删除后写入应被拒绝")
                .code(),
            ErrorCode::VaultSnapshotUnavailable
        );
        assert!(fixture
            .store
            .swarm_get_input(id, &input.input_id)
            .await
            .unwrap()
            .is_none());
    }
    assert_eq!(fixture.store.swarm_last_seq(id).await.unwrap(), 0);
    assert_eq!(
        fixture
            .actor
            .get_session(&logical(id))
            .await
            .unwrap()
            .vault_ids,
        vec![vault]
    );
    for report in rotated.shutdown_all().await {
        assert!(report.complete, "测试宿主未退出");
    }
    fixture.close_hosts().await;
}

fn terminal_session(event: &StreamEvent) -> Option<&OfficialSession> {
    match event {
        StreamEvent::Official(
            OfficialEvent::SessionIdle { session, .. }
            | OfficialEvent::SessionFailed { session, .. },
        ) => Some(session),
        _ => None,
    }
}

async fn live_terminal(receiver: &mut SubscriptionStream) -> OfficialSession {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = receiver.recv().await.expect("接收 live 事件");
            if let Some(session) = terminal_session(&event) {
                return session.clone();
            }
        }
    })
    .await
    .expect("未收到 live 终态")
}

#[tokio::test]
async fn five_official_projections_agree_and_leave_ordinary_sessions_unchanged() {
    let fixture = Fixture::new();
    let known = vec![fixture.vault().await, fixture.vault().await];
    let mut ordered = known.clone();
    ordered.sort_unstable();
    let reverse: Vec<_> = ordered.iter().rev().cloned().collect();
    let fake = InMemorySwarmService::new(fixture.store.clone(), ServiceConfig::default());
    for (id, ids, mut create) in [
        (
            "project-vault",
            ordered,
            hosted("project-vault", json!(reverse)),
        ),
        (
            "project-plain",
            Vec::new(),
            json!({"logicalId":"project-plain"}),
        ),
    ] {
        create["stream"] = json!(true);
        let stream = fixture.request(Method::POST, SESSIONS, Some(create)).await;
        let OfficialEvent::SessionCreated { session, .. } = first_sse(stream).await else {
            panic!("首帧不是官方 created 事件");
        };
        assert_eq!(session.vault_ids, ids, "OfficialSession::from_session_view");
        assert_eq!(session.id, id);

        let view = fixture.actor.get_session(&logical(id)).await.unwrap();
        assert_eq!(view.vault_ids, ids, "project_session");
        let get = json_response(
            fixture.request(Method::GET, &path(id), None).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(get["vault_ids"], json!(ids));
        let patch = fixture
            .post(
                &path(id),
                json!({"metadata":{"check":"projection"}}),
                StatusCode::OK,
            )
            .await;
        assert_eq!(patch["vault_ids"], json!(ids));

        // 观察 fake 的官方终态，使用同一个已装配的持久会话，不为它分配第二个 root。
        let (_, mut fake_live) = fake
            .open_stream(&logical(id))
            .await
            .expect("pre-subscribe")
            .into_parts();
        fake.submit_input(&logical(id), user_input(InputMode::Turn))
            .await
            .expect("执行 fake turn");
        assert_eq!(
            live_terminal(&mut fake_live).await.vault_ids,
            ids,
            "InMemorySwarmService::official_session"
        );

        let (sender, live) = broadcast::channel(64);
        let mut live = SubscriptionStream::detached(live);
        let log = ItemLog::new(
            id,
            fixture.store.clone(),
            sender,
            Arc::new(AtomicU64::new(0)),
        );
        for (status, outcome) in [
            ("idle", TurnOutcome::Completed("end_turn".to_owned())),
            (
                "failed",
                TurnOutcome::Failed {
                    code: -32603,
                    message: "测试终态".to_owned(),
                },
            ),
        ] {
            let (_, user_item) = log.record_user_input(None, "检查 live 投影").await.unwrap();
            log.begin_turn(status, &turn_id_for_item(&user_item))
                .await
                .unwrap();
            log.finish_turn(status, outcome).await;
            let session = live_terminal(&mut live).await;
            assert_eq!(session.status, status);
            assert_eq!(session.vault_ids, ids, "StatusReader::official_session");
        }
        if !ids.is_empty() {
            fixture
                .vaults
                .delete_vault(&known[0])
                .await
                .expect("软硬删除不改变会话投影");
        }
        let replay = fixture
            .actor
            .subscribe(&logical(id), EventCursor::after(0))
            .await
            .unwrap();
        let replayed: Vec<_> = replay
            .backlog()
            .iter()
            .filter_map(terminal_session)
            .collect();
        assert!(replayed.iter().any(|session| session.status == "idle"));
        assert!(replayed.iter().any(|session| session.status == "failed"));
        assert!(
            replayed.iter().all(|session| session.vault_ids == ids),
            "OfficialReplay"
        );
    }
    let list = json_response(
        fixture.request(Method::GET, SESSIONS, None).await,
        StatusCode::OK,
    )
    .await;
    let data = list["data"].as_array().unwrap();
    assert_eq!(data.len(), 2);
    for row in data {
        if row["id"] == "project-vault" {
            let mut expected = known.clone();
            expected.sort_unstable();
            assert_eq!(
                row["vault_ids"],
                json!(expected),
                "删除后 list 仍投影持久配置"
            );
        } else {
            assert_eq!(row["id"], "project-plain");
            assert_eq!(row["environment"], json!({"type":"none"}));
            assert_eq!(row["vault_ids"], json!([]));
        }
    }
    assert_eq!(
        fixture
            .bridge
            .events()
            .iter()
            .filter(|event| matches!(event, Event::Reserved(_)))
            .count(),
        1
    );
    fixture.close_hosts().await;
}
