//! Swarm 65 P0: a restarted Mini must settle approvals it can no longer answer.
//!
//! The store is the only thing that survives a Mini restart. A new
//! `AcpSwarmService` builds no activation hook, so the persisted `pending`
//! approval is replayed as a current action even though the host that could
//! answer it is gone. Cluster settles the same rows in `on_start`
//! (`actor/swarm.rs:295-322` via `settle_orphan_approvals`): with an open turn
//! the settlement is `actor_lost`, and the last `requires_action` snapshot is
//! empty.
//!
//! The case stays `#[ignore]` until P2/P4 give both entry points one activation
//! path; the default suite must not encode the current leak as a pass.

use std::sync::Arc;

use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::domain::{EventCursor, LogicalId, OfficialEvent, StreamEvent};
use peri_swarm::service::SessionCommands;
use peri_swarm::store::{MemorySwarmStore, SwarmStore};

use crate::swarm_fixture::ApprovalSeed;

const LOGICAL_ID: &str = "agent-p0-recovery";
const ROOT_SESSION_ID: &str = "0192f0c5-0000-7000-8000-00000000cc01";

fn service_config(tmp: &tempfile::TempDir) -> ActorServiceConfig {
    ActorServiceConfig {
        // No model or ACP host is reached: subscribe only reads the store.
        settings_json: Some("{}".to_owned()),
        session_store_path: Some(tmp.path().join("threads.db")),
        model: Some("configured-model".to_owned()),
        channel_capacity: 16,
        ..ActorServiceConfig::default()
    }
}

/// The last approval snapshot the subscription would render.
fn last_required_actions(events: &[StreamEvent]) -> Option<&[serde_json::Value]> {
    events.iter().rev().find_map(|event| match event {
        StreamEvent::Official(OfficialEvent::RequiresAction { session, .. }) => {
            Some(session.required_actions.as_slice())
        }
        _ => None,
    })
}

#[ignore = "P0 red: Mini restart does not settle orphan approvals; fix in P2/P4"]
#[tokio::test]
async fn mini_restart_settles_the_orphan_approval() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let seed = ApprovalSeed::new(LOGICAL_ID, ROOT_SESSION_ID, tmp.path());
    seed.apply(store.as_ref()).await.expect("approval seed");

    // Same store, no previous runtime and no `shutdown_all`: this is the Mini
    // process after a hard restart. Only persisted rows remain.
    let service = AcpSwarmService::new(Arc::clone(&store), service_config(&tmp));
    let logical = LogicalId::parse(LOGICAL_ID).expect("logical id");
    let subscription = service
        .subscribe(&logical, EventCursor::START)
        .await
        .expect("subscribe from START");

    // Replay from START still renders the opening frame, but the current
    // snapshot must not resurrect the settled request. Capture it before the
    // durable assertion so a red run shows both the missing settlement and the
    // resurrected action.
    let replayed: Vec<serde_json::Value> = last_required_actions(subscription.backlog())
        .expect("replay must publish a requires_action snapshot")
        .to_vec();

    // The waiting turn means the old host cannot answer, but it has not
    // finished either: the durable settlement is `actor_lost`.
    let settlement = store
        .swarm_items_after(LOGICAL_ID, 1, 10)
        .await
        .expect("items after the opening approval")
        .into_iter()
        .find(|row| {
            row.payload["requestId"] == seed.request_id && row.payload["state"] == "settled"
        });
    let Some(settlement) = settlement else {
        panic!(
            "Mini restart left approval {} pending: no settled row was appended after seq 1; \
             restart replay still projects {replayed:?} (cluster settles it on start; fix in \
             P2/P4)",
            seed.request_id
        );
    };
    assert_eq!(
        settlement.payload["reason"], "actor_lost",
        "the seeded turn is still open, so the approval is not merely turn-ended"
    );
    assert!(
        settlement.payload["decision"].is_null(),
        "an orphan approval is settled without a decision: {}",
        settlement.payload
    );

    assert!(
        replayed.is_empty(),
        "restart replay still projects the orphan approval as answerable: {replayed:?}"
    );
}
