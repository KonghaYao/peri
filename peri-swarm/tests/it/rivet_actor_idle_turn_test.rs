use super::*;
use peri_swarm::actor::swarm::actor_config;
use peri_swarm::domain::{TurnStatus, TurnsWindow};
use tokio::sync::Notify;

const IDLE_TIMEOUT: Duration = Duration::from_millis(700);

#[derive(Default)]
struct ModelGate {
    entered: Notify,
    respond: Notify,
}

async fn gated_chat(State(gate): State<Arc<ModelGate>>, body: Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap();
    if !is_background_helper(&request) {
        gate.entered.notify_one();
        gate.respond.notified().await;
    }
    sse_response(&["completed after the idle timeout".to_owned()], 0, "idle")
}

/// [回归测试] `wait_until` 单独不阻止 Rivet idle sleep；长 turn 必须保持原 activation。
#[ignore = "需要本地 Rivet 3.1.1；在独立测试进程中运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submitted_turn_completes_after_the_actor_idle_timeout() {
    clear_telemetry_env();
    let gate = Arc::new(ModelGate::default());
    let router = Router::new()
        .fallback(any(gated_chat))
        .with_state(Arc::clone(&gate));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let model = tokio::spawn(async move { axum::serve(listener, router).await });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(MemorySwarmStore::new());
    install_deployment(StaticDeployment::new(
        store.clone(),
        ActorServiceConfig {
            settings_json: Some(settings_json(&format!("http://{address}/v1"))),
            session_store_path: Some(tmp.path().join("threads.db")),
            ..ActorServiceConfig::cluster_closed()
        },
    ));
    let mut config = actor_config();
    config.sleep_timeout = IDLE_TIMEOUT;
    config.sleep_grace_period = Duration::from_secs(2);
    let mut registry = rivetkit::Registry::new();
    registry.register_actor_with::<SwarmActor>(ACTOR_NAME, config);
    let engine = rivetkit::test::setup(registry).await.unwrap();
    let logical_id = LogicalId::parse("agent-idle-turn").unwrap();
    let actor = engine.actor_with_key::<SwarmActor>(ACTOR_NAME, ["agent", logical_id.as_str()]);
    actor.send(Info {}).await.unwrap();
    let service =
        RivetSwarmService::new(engine.client().clone(), store.clone(), Default::default());
    service
        .create_session(CreateSessionCommand {
            logical_id: logical_id.clone(),
            cwd: tmp.path().to_path_buf(),
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            metadata: Default::default(),
            prompt_cache_options: Default::default(),
            initial_input: None,
            initial_input_id: None,
            saved_agent: None,
            environment: EnvironmentKind::None,
            environment_id: None,
            vault_ids: Default::default(),
            vault_allowed_domains: None,
            root_session_id: None,
            defer_initial_turn: false,
        })
        .await
        .unwrap();
    let outcome = service
        .submit_input(
            &logical_id,
            user_input("idle-test", "keep this turn running"),
        )
        .await
        .unwrap();
    assert_eq!(outcome.disposition, Disposition::Inserted);
    timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("ACP 已向模型派发 turn");
    // 等待期间只访问持久视图，不发送会重置 Rivet idle 计时的请求。
    tokio::time::sleep(IDLE_TIMEOUT * 5).await;
    let window = TurnsWindow {
        order: ItemOrder::Asc,
        after: None,
        limit: 2,
    };
    let turns = store
        .swarm_turn_page(logical_id.as_str(), &window)
        .await
        .unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].status, TurnStatus::InProgress);
    gate.respond.notify_one();
    let terminal = timeout(Duration::from_secs(10), async {
        loop {
            let row = store
                .swarm_get_turn(logical_id.as_str(), &turns[0].turn_id)
                .await
                .unwrap()
                .unwrap();
            if !row.status.is_open() {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("原 turn 应进入终态");
    assert_eq!(terminal.status, TurnStatus::Completed);
    assert!(terminal.completed_at.is_some());
    engine.shutdown().await;
    model.abort();
}
