//! 共享激活的单测（P2 S4）：单飞、无行、Vault 锁存、creating 不结算、尾游标回退。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;

use super::*;
use crate::domain::{
    EnvironmentKind, EnvironmentRef, ItemKind, ItemOrder, ItemSource, SessionsWindow, TurnStatus,
    TurnsWindow,
};
use crate::store::{
    InputPut, MemorySwarmStore, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionUpdate, SwarmTurnRow, SwarmTurnUsageRow,
    VaultStore,
};
use crate::vaults::VaultError;

const KEY: &str = "agent-activation";
const ROOT: &str = "0192f0c5-0000-7000-8000-00000000dd01";

fn logical() -> LogicalId {
    LogicalId::parse(KEY).expect("valid logical id")
}

fn row(state: SessionState, last_item_seq: u64) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: KEY.to_owned(),
        root_session_id: ROOT.to_owned(),
        actor_key: format!("agent/{KEY}"),
        cwd: "/tmp/activation".to_owned(),
        state,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: Default::default(),
        environment: EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq,
    }
}

fn executor(store: Arc<dyn SwarmStore>) -> AcpSwarmService {
    SessionFactory::per_activation(store, ActorServiceConfig::cluster_closed(), None)
        .executor(logical())
}

async fn seed_open_approval(store: &dyn SwarmStore, state: SessionState) {
    store.swarm_upsert_session(row(state, 1)).await.unwrap();
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: KEY.to_owned(),
            turn_id: "turn_seeded".to_owned(),
            status: TurnStatus::Waiting,
            created_at: 1,
            started_at: Some(1),
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await
        .unwrap();
    store
        .swarm_append_item(SwarmItemRow {
            logical_id: KEY.to_owned(),
            seq: 1,
            item_id: "itim_approval_seeded".to_owned(),
            kind: ItemKind::Approval,
            source: ItemSource::root(),
            payload: json!({
                "state": "pending",
                "requestId": "appr_seeded",
                "turnId": "turn_seeded",
            }),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            truncated: false,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn activation_is_single_flight_and_reads_the_row_once() {
    let store = Arc::new(CountingStore::new());
    store
        .inner
        .swarm_upsert_session(row(SessionState::Idle, 0))
        .await
        .unwrap();
    let service = executor(store.clone());

    let (first, second) = tokio::join!(service.activate(), service.activate());
    let (first, second) = (first.unwrap(), second.unwrap());

    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(store.row_reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        first.row.as_ref().map(|row| row.logical_id.as_str()),
        Some(KEY)
    );
}

#[tokio::test]
async fn an_absent_row_activates_empty() {
    let activation = executor(Arc::new(CountingStore::new()))
        .activate()
        .await
        .unwrap();

    assert!(activation.row.is_none());
    assert_eq!(activation.last_item_seq, 0);
}

#[tokio::test]
async fn a_vault_generation_only_latches_the_unconfirmed_stop() {
    let store = Arc::new(CountingStore::new());
    store
        .inner
        .swarm_upsert_session(SwarmSessionRow {
            environment: EnvironmentRef {
                kind: EnvironmentKind::OpenAiHosted,
                id: Some("env_vlt_activation".to_owned()),
            },
            ..row(SessionState::Idle, 1)
        })
        .await
        .unwrap();

    let activation = executor(store.clone()).activate().await.unwrap();

    assert_eq!(
        activation.row.as_ref().expect("the row exists").state,
        SessionState::VaultStopUnconfirmed
    );
    assert_eq!(
        store
            .inner
            .swarm_get_session(KEY)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::VaultStopUnconfirmed
    );
}

#[tokio::test]
async fn a_creating_row_does_not_settle_its_approval() {
    let store = Arc::new(CountingStore::new());
    seed_open_approval(&store.inner, SessionState::Creating).await;

    let activation = executor(store.clone()).activate().await.unwrap();

    assert_eq!(
        activation.row.as_ref().expect("the row exists").state,
        SessionState::Creating
    );
    let items = store.inner.swarm_items_after(KEY, 0, 10).await.unwrap();
    assert_eq!(items.len(), 1, "the create path owns its own recovery");
    assert_eq!(items[0].payload["state"], "pending");
}

#[tokio::test]
async fn a_tail_read_failure_falls_back_to_the_session_row() {
    let store = Arc::new(CountingStore::new());
    store.last_seq_fails.store(true, Ordering::SeqCst);
    store
        .inner
        .swarm_upsert_session(row(SessionState::Idle, 9))
        .await
        .unwrap();

    let activation = executor(store).activate().await.unwrap();

    assert_eq!(activation.last_item_seq, 9);
}

#[tokio::test]
async fn delete_resets_the_activation_for_the_next_generation() {
    let store = Arc::new(CountingStore::new());
    store
        .inner
        .swarm_upsert_session(row(SessionState::Idle, 0))
        .await
        .unwrap();
    let service = executor(store.clone());
    let first = service.activate().await.unwrap();

    service.delete_session(&logical()).await.unwrap();
    store
        .inner
        .swarm_upsert_session(row(SessionState::Idle, 2))
        .await
        .unwrap();
    let second = service.activate().await.unwrap();

    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(second.row.as_ref().map(|row| row.last_item_seq), Some(2));
    // Activation, `delete_session`'s row read, and the post-delete activation.
    assert_eq!(store.row_reads.load(Ordering::SeqCst), 3);
}

/// 除行读取/尾游标注入外全部转发到内存存储。
struct CountingStore {
    inner: MemorySwarmStore,
    row_reads: AtomicUsize,
    last_seq_fails: AtomicBool,
}

impl CountingStore {
    fn new() -> Self {
        Self {
            inner: MemorySwarmStore::new(),
            row_reads: AtomicUsize::new(0),
            last_seq_fails: AtomicBool::new(false),
        }
    }
}

macro_rules! forward_store_methods {
    ($(async fn $method:ident($($arg:ident: $arg_type:ty),*) -> $ret:ty;)*) => {
        #[async_trait]
        impl SwarmStore for CountingStore {
            fn swarm_vaults(&self) -> Result<&dyn VaultStore, VaultError> {
                self.inner.swarm_vaults()
            }

            async fn swarm_get_session(
                &self,
                logical_id: &str,
            ) -> Result<Option<SwarmSessionRow>, StoreError> {
                self.row_reads.fetch_add(1, Ordering::SeqCst);
                self.inner.swarm_get_session(logical_id).await
            }

            async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError> {
                if self.last_seq_fails.load(Ordering::SeqCst) {
                    return Err(StoreError::Unavailable("injected last_seq failure".to_owned()));
                }
                self.inner.swarm_last_seq(logical_id).await
            }

            $(async fn $method(&self, $($arg: $arg_type),*) -> $ret {
                self.inner.$method($($arg),*).await
            })*
        }
    };
}

forward_store_methods! {
    async fn swarm_upsert_session(row: SwarmSessionRow) -> Result<(), StoreError>;
    async fn swarm_create_hosted_session(row: SwarmSessionRow, binding: SwarmBindingRow, require_existing: bool) -> Result<(), StoreError>;
    async fn swarm_update_session(update: SwarmSessionUpdate) -> Result<(), StoreError>;
    async fn swarm_patch_session(patch: SwarmSessionPatch) -> Result<(), StoreError>;
    async fn swarm_list_sessions(window: &SessionsWindow) -> Result<Vec<SwarmSessionRow>, StoreError>;
    async fn swarm_unsettled_sessions(after: Option<&str>, limit: u32) -> Result<Vec<SwarmSessionRow>, StoreError>;
    async fn swarm_delete_session(logical_id: &str) -> Result<(), StoreError>;
    async fn swarm_append_item(row: SwarmItemRow) -> Result<(), StoreError>;
    async fn swarm_append_items(rows: &[SwarmItemRow], progress: Option<SwarmSessionUpdate>) -> Result<(), StoreError>;
    async fn swarm_items_after(logical_id: &str, after: u64, limit: u32) -> Result<Vec<SwarmItemRow>, StoreError>;
    async fn swarm_items_before(logical_id: &str, before: Option<u64>, limit: u32) -> Result<Vec<SwarmItemRow>, StoreError>;
    async fn swarm_item_page(logical_id: &str, order: ItemOrder, after: Option<u64>, limit: u32) -> Result<SwarmItemPage, StoreError>;
    async fn swarm_get_item(logical_id: &str, item_id: &str) -> Result<Option<SwarmItemRow>, StoreError>;
    async fn swarm_put_input(row: SwarmInputRow) -> Result<InputPut, StoreError>;
    async fn swarm_get_input(logical_id: &str, input_id: &str) -> Result<Option<SwarmInputRow>, StoreError>;
    async fn swarm_set_input_state(logical_id: &str, input_id: &str, state: crate::domain::InputState) -> Result<bool, StoreError>;
    async fn swarm_put_binding(row: SwarmBindingRow) -> Result<(), StoreError>;
    async fn swarm_get_binding(logical_env_id: &str) -> Result<Option<SwarmBindingRow>, StoreError>;
    async fn swarm_environment_in_use(logical_env_id: &str) -> Result<bool, StoreError>;
    async fn swarm_delete_binding_if_unreferenced(logical_env_id: &str) -> Result<bool, StoreError>;
    async fn swarm_list_bindings(after: Option<&str>, order: ItemOrder, limit: u32) -> Result<Vec<SwarmBindingRow>, StoreError>;
    async fn swarm_upsert_turn(row: SwarmTurnRow) -> Result<(), StoreError>;
    async fn swarm_record_turn_usage(logical_id: &str, turn_id: &str, created_at: i64, started_at: Option<i64>, usage: &serde_json::Value) -> Result<(), StoreError>;
    async fn swarm_get_turn(logical_id: &str, turn_id: &str) -> Result<Option<SwarmTurnRow>, StoreError>;
    async fn swarm_latest_failed_turn(logical_id: &str) -> Result<Option<SwarmTurnRow>, StoreError>;
    async fn swarm_turn_page(logical_id: &str, window: &TurnsWindow) -> Result<Vec<SwarmTurnRow>, StoreError>;
    async fn swarm_session_usage_turns(logical_id: &str, limit: u32) -> Result<Vec<SwarmTurnUsageRow>, StoreError>;
    async fn swarm_turn_usage_window(start_at: i64, end_at: i64, limit: u32) -> Result<Vec<SwarmTurnUsageRow>, StoreError>;
    async fn swarm_close_open_turns(logical_id: &str, status: TurnStatus, completed_at: i64, error: Option<serde_json::Value>) -> Result<u64, StoreError>;
    async fn swarm_transition_turns(logical_id: &str, turn_id: Option<&str>, transition: crate::store::TurnTransition) -> Result<u64, StoreError>;
    async fn swarm_has_open_turn(logical_id: &str) -> Result<bool, StoreError>;
}
