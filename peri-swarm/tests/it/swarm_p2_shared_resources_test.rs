//! Swarm 65 P2/S5: cross-key resources keep their scope when Mini shares them.
//!
//! The environment cases pin the store transactions that replace the old
//! process-wide attach lock: concurrent attaches reuse one binding, deleting a
//! shared environment stops its sandbox only when the last reference is gone,
//! and an attach racing the last delete never lands on a stopped environment.
//!
//! The Vault and shutdown cases pin the executor boundary: every key stops only
//! its own Vault host, and the directory fans the stop out under one absolute
//! deadline instead of one grace per key.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use peri_swarm::actor::service::{ActorServiceConfig, LocalSessionDirectory, SessionFactory};
use peri_swarm::actor::vault_mount::VaultRuntimeConfig;
use peri_swarm::config::VaultConfig;
use peri_swarm::domain::{
    AgentDefinition, AgentPatch, AgentRow, EnvironmentKind, LogicalId, SavedAgentSelection,
    SessionState, UpdateField,
};
use peri_swarm::sandbox::{SandboxClient, SandboxClientConfig};
use peri_swarm::service::{
    CreateSessionCommand, ProductionSwarmService, SessionCommands, SwarmService,
};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use peri_swarm::vaults::session::VaultIds;
use peri_swarm::vaults::VaultService;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;
use url::Url;

use crate::sandbox_stub::SandboxStub;
use crate::session_vaults::bridge::StrictBridge;
use crate::swarm_fixture::{GateMethod, GatedStore};

type Mini = Arc<ProductionSwarmService<Arc<LocalSessionDirectory>>>;

fn settings_json() -> String {
    json!({
        "config": {
            "active_alias": "sonnet",
            "providers": [{
                "id": "local-stub",
                "type": "openai",
                "apiKey": "test-key-not-a-credential",
                "baseUrl": "http://127.0.0.1:9/v1",
            }],
            "profiles": {
                "sonnet": { "provider": "local-stub", "model": "stub-model" }
            }
        }
    })
    .to_string()
}

fn config(tmp: &tempfile::TempDir) -> ActorServiceConfig {
    ActorServiceConfig {
        settings_json: Some(settings_json()),
        session_store_path: Some(tmp.path().join("threads.db")),
        channel_capacity: 64,
        ..ActorServiceConfig::cluster_closed()
    }
}

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

fn command(
    logical: &str,
    cwd: &Path,
    environment: EnvironmentKind,
    environment_id: Option<String>,
    vault_ids: VaultIds,
) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: id(logical),
        cwd: cwd.to_path_buf(),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment,
        environment_id,
        vault_ids,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

/// Mini assembly: one factory, one keyed directory, one shared production face.
fn mini(
    store: Arc<dyn SwarmStore>,
    mut config: ActorServiceConfig,
    sandbox: Option<SandboxClient>,
) -> (Arc<LocalSessionDirectory>, Mini) {
    // Session commands bind environments through the executor config; the
    // production face uses the same client for the environment endpoints.
    config.sandbox = sandbox.clone();
    let factory = SessionFactory::per_activation(Arc::clone(&store), config, None);
    let directory = Arc::new(LocalSessionDirectory::new(factory, Arc::clone(&store)));
    let service = Arc::new(ProductionSwarmService::with_commands(
        store,
        sandbox,
        Arc::clone(&directory),
    ));
    (directory, service)
}

fn sandbox(stub_url: &str) -> SandboxClient {
    SandboxClient::new(SandboxClientConfig {
        base_url: Url::parse(stub_url).expect("sandbox URL"),
        token: Some("outer-sandbox-token".to_owned()),
    })
}

async fn shutdown(directory: &LocalSessionDirectory) {
    for report in directory
        .shutdown_all_and_settle(Duration::from_secs(10))
        .await
    {
        assert!(report.complete, "host did not exit: {}", report.report);
    }
}

#[tokio::test]
async fn concurrent_attaches_reuse_one_environment_binding() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let tmp = tempfile::tempdir().expect("workspace");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let (directory, service) = mini(store.clone(), config(&tmp), Some(sandbox(&url)));

    let env = service.create_environment().await.expect("environment");
    let env_id = env.id.clone();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let first = {
        let service = Arc::clone(&service);
        let barrier = Arc::clone(&barrier);
        let cwd = tmp.path().to_path_buf();
        let env_id = env_id.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            service
                .create_session(command(
                    "agent-attach-a",
                    &cwd,
                    EnvironmentKind::OpenAiHosted,
                    Some(env_id),
                    VaultIds::Keep,
                ))
                .await
        })
    };
    let second = {
        let service = Arc::clone(&service);
        let cwd = tmp.path().to_path_buf();
        let attached_env = env_id.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            service
                .create_session(command(
                    "agent-attach-b",
                    &cwd,
                    EnvironmentKind::OpenAiHosted,
                    Some(attached_env),
                    VaultIds::Keep,
                ))
                .await
        })
    };
    first.await.expect("first join").expect("first attach");
    second.await.expect("second join").expect("second attach");

    assert_eq!(stub.reserves.lock().len(), 1, "attach must not reserve");
    assert!(stub.stops.lock().is_empty(), "attach must not stop");
    let binding = store
        .swarm_get_binding(&env_id)
        .await
        .expect("binding read")
        .expect("binding row");
    assert!(
        matches!(
            binding.logical_id.as_str(),
            "agent-attach-a" | "agent-attach-b"
        ),
        "one of the two attached sessions owns the binding"
    );

    shutdown(&directory).await;
}

#[tokio::test]
async fn deleting_two_sessions_of_one_environment_stops_it_once() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let tmp = tempfile::tempdir().expect("workspace");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let (directory, service) = mini(store.clone(), config(&tmp), Some(sandbox(&url)));

    let env_id = service.create_environment().await.expect("environment").id;
    for logical in ["agent-shared-a", "agent-shared-b"] {
        service
            .create_session(command(
                logical,
                tmp.path(),
                EnvironmentKind::OpenAiHosted,
                Some(env_id.clone()),
                VaultIds::Keep,
            ))
            .await
            .expect("shared attach");
    }

    directory
        .delete_session(&id("agent-shared-a"))
        .await
        .expect("first delete");
    assert!(
        stub.stops.lock().is_empty(),
        "a surviving reference keeps the environment"
    );
    let binding = store
        .swarm_get_binding(&env_id)
        .await
        .expect("binding read")
        .expect("surviving binding");
    assert_eq!(binding.logical_id, "agent-shared-b");

    directory
        .delete_session(&id("agent-shared-b"))
        .await
        .expect("last delete");
    assert_eq!(
        stub.stops.lock().len(),
        1,
        "the last reference stops the sandbox exactly once"
    );
    assert!(store
        .swarm_get_binding(&env_id)
        .await
        .expect("binding read")
        .is_none());
}

#[tokio::test]
async fn a_delete_racing_an_attach_never_leaves_a_stopped_environment_attached() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let tmp = tempfile::tempdir().expect("workspace");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let (directory, service) = mini(store.clone(), config(&tmp), Some(sandbox(&url)));

    let env_id = service.create_environment().await.expect("environment").id;
    service
        .create_session(command(
            "agent-race-old",
            tmp.path(),
            EnvironmentKind::OpenAiHosted,
            Some(env_id.clone()),
            VaultIds::Keep,
        ))
        .await
        .expect("old session");
    let door = Arc::new(tokio::sync::Barrier::new(2));

    let delete = {
        let directory = Arc::clone(&directory);
        let door = Arc::clone(&door);
        tokio::spawn(async move {
            door.wait().await;
            directory.delete_session(&id("agent-race-old")).await
        })
    };
    let attach = {
        let service = Arc::clone(&service);
        let door = Arc::clone(&door);
        let cwd = tmp.path().to_path_buf();
        let env_id = env_id.clone();
        tokio::spawn(async move {
            door.wait().await;
            service
                .create_session(command(
                    "agent-race-new",
                    &cwd,
                    EnvironmentKind::OpenAiHosted,
                    Some(env_id),
                    VaultIds::Keep,
                ))
                .await
        })
    };
    let deleted = delete.await.expect("delete join");
    let attached = attach.await.expect("attach join");
    let stops = stub.stops.lock().len();

    deleted.expect("delete the old session");
    match attached {
        Ok(_) => {
            assert_eq!(stops, 0, "an attached survivor must not be stopped");
            let row = store
                .swarm_get_session("agent-race-new")
                .await
                .expect("session read")
                .expect("new session row");
            assert_eq!(row.environment.id.as_deref(), Some(env_id.as_str()));
            directory
                .delete_session(&id("agent-race-new"))
                .await
                .expect("cleanup delete");
            assert_eq!(stub.stops.lock().len(), 1);
        }
        Err(_) => assert_eq!(
            stops, 1,
            "a failed attach must be the lost last reference, not a live one"
        ),
    }
    shutdown(&directory).await;
}

fn vault_key() -> Option<Arc<peri_swarm::vaults::crypto::VaultKey>> {
    let mut bytes = zeroize::Zeroizing::new([0_u8; 32]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .expect("test key material");
    VaultConfig::from_env_map(&|name| match name {
        "PERI_SWARM_VAULTS_ENABLED" => Some("true".to_owned()),
        "PERI_SWARM_VAULT_KEY" => Some(URL_SAFE_NO_PAD.encode(bytes.as_ref())),
        _ => None,
    })
    .expect("vault config")
    .key()
    .cloned()
}

#[tokio::test]
async fn two_vault_sessions_stop_their_own_host_once() {
    let tmp = tempfile::tempdir().expect("workspace");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let bridge = Arc::new(StrictBridge::default());
    let key = vault_key();
    let mut config = config(&tmp);
    config.vaults = VaultRuntimeConfig::new(key.clone(), Some(bridge.clone()));
    let factory = SessionFactory::per_activation(Arc::clone(&store), config, None);
    let first = factory.executor(id("agent-vault-a"));
    let second = factory.executor(id("agent-vault-b"));
    let vault = VaultService::new(Arc::clone(&store), key)
        .create_vault(None, Default::default())
        .await
        .expect("vault")
        .id;

    for (executor, logical) in [(&first, "agent-vault-a"), (&second, "agent-vault-b")] {
        executor
            .create_session(command(
                logical,
                tmp.path(),
                EnvironmentKind::OpenAiHosted,
                None,
                VaultIds::Replace(vec![vault.clone()]),
            ))
            .await
            .expect("vault session");
    }

    // Sequential stops expose cross-key ownership: the first key must not touch
    // the other key's still-live host, and the second must not fence it again.
    let reports = first.shutdown_all().await;
    assert_eq!(reports.len(), 1, "only this key's host stopped");
    let untouched = store
        .swarm_get_session("agent-vault-b")
        .await
        .expect("session read")
        .expect("session row");
    assert_eq!(
        untouched.state,
        SessionState::Idle,
        "the first key's shutdown latched the other key's Vault host"
    );
    let reports = second.shutdown_all().await;
    assert_eq!(reports.len(), 1, "each key stops its own host once");
    assert_eq!(
        bridge.fence_count(),
        2,
        "one stop per Vault host, not one per ledger view"
    );
    for logical in ["agent-vault-a", "agent-vault-b"] {
        let row = store
            .swarm_get_session(logical)
            .await
            .expect("session read")
            .expect("session row");
        assert_eq!(
            row.state,
            SessionState::VaultStopUnconfirmed,
            "retirement latches the stop decision instead of leaving the host adoptable"
        );
    }
}

#[tokio::test]
async fn directory_shutdown_fans_out_under_one_deadline() {
    let tmp = tempfile::tempdir().expect("workspace");
    let gated = Arc::new(GatedStore::new(Arc::new(MemorySwarmStore::new())));
    let (directory, _service) = mini(gated.port(), config(&tmp), None);
    for logical in ["agent-fan-a", "agent-fan-b"] {
        directory
            .create_session(command(
                logical,
                tmp.path(),
                EnvironmentKind::None,
                None,
                VaultIds::Keep,
            ))
            .await
            .expect("session");
    }

    let a_gate = gated.gate(GateMethod::GetSession, "agent-fan-a");
    let b_gate = gated.gate(GateMethod::GetSession, "agent-fan-b");
    let shutdown = {
        let directory = Arc::clone(&directory);
        tokio::spawn(async move {
            directory
                .shutdown_all_and_settle(Duration::from_secs(5))
                .await
        })
    };
    assert!(
        a_gate.entered(Duration::from_secs(5)).await,
        "the first key never reached settlement"
    );
    let both_running = b_gate.entered(Duration::from_secs(2)).await;
    a_gate.release();
    b_gate.release();
    let reports = shutdown.await.expect("shutdown join");

    assert!(
        both_running,
        "the second key was still waiting for the first: the fan-out is sequential"
    );
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|report| report.complete));
}

#[tokio::test]
async fn a_saved_agent_snapshot_stays_a_single_registry_read() {
    let tmp = tempfile::tempdir().expect("workspace");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let (directory, _service) = mini(store.clone(), config(&tmp), None);
    let agents = store.swarm_agents().expect("agent store");
    agents
        .create_agent(AgentRow {
            id: "agent_snapshot".to_owned(),
            created_at: 1,
            updated_at: 1,
            definition: AgentDefinition {
                instructions: Some("first".to_owned()),
                name: Some("first-name".to_owned()),
                ..AgentDefinition::new("first-model")
            },
        })
        .await
        .expect("agent");

    let selection = SavedAgentSelection::http("agent_snapshot", Default::default());
    let mut before = command(
        "agent-snapshot-before",
        tmp.path(),
        EnvironmentKind::None,
        None,
        VaultIds::Keep,
    );
    before.saved_agent = Some(selection.clone());
    let before = directory
        .create_session(before)
        .await
        .expect("before")
        .session;

    agents
        .update_agent(
            "agent_snapshot",
            AgentPatch {
                model: Some("second-model".to_owned()),
                instructions: UpdateField::Set("second".to_owned()),
                name: UpdateField::Set("second-name".to_owned()),
                updated_at: 2,
                ..AgentPatch::default()
            },
        )
        .await
        .expect("agent update");

    let mut after = command(
        "agent-snapshot-after",
        tmp.path(),
        EnvironmentKind::None,
        None,
        VaultIds::Keep,
    );
    after.saved_agent = Some(selection);
    let after = directory
        .create_session(after)
        .await
        .expect("after")
        .session;
    let before_again = directory
        .get_session(&id("agent-snapshot-before"))
        .await
        .expect("re-read before");

    assert_eq!(before.agent.id, "agent_snapshot");
    assert_eq!(before.agent.model, "first-model");
    assert_eq!(before.agent.instructions.as_deref(), Some("first"));
    assert_eq!(before.agent.name.as_deref(), Some("first-name"));
    assert_eq!(after.agent.model, "second-model");
    assert_eq!(after.agent.instructions.as_deref(), Some("second"));
    assert_eq!(after.agent.name.as_deref(), Some("second-name"));
    assert_eq!(
        before_again.agent, before.agent,
        "a later Agent update must not rewrite a persisted snapshot"
    );

    shutdown(&directory).await;
}
