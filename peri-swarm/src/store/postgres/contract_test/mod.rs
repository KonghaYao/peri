//! Item, turn and environment-binding contract tests for the PostgreSQL state
//! store (real server, private schema per test from [`super::test_fixture`]).
//!
//! These pin the properties the actor and the SSE replay depend on: strictly
//! increasing `seq`, item-grouped cursors, one write unit per append run,
//! `created_at` kept across the turn upsert, and the binding hand-over.

use std::sync::Arc;

use crate::domain::{
    EnvironmentKind, EnvironmentRef, ItemOrder, SessionState, TurnStatus, TurnsWindow,
};
use crate::store::{StoreError, SwarmSessionUpdate, SwarmStore, TurnClaim, TurnReservation};

use super::test_fixture::{binding, input, item, now, session, turn, TestSchema};

mod environments;
mod items;
mod sessions;
mod turns;

/// Two sessions of one hosted environment, both with rows a delete must carry.
async fn seed_shared_environment(
    fixture: &TestSchema,
    store: &crate::store::SwarmStateStore,
    run: usize,
) -> (String, String, String) {
    let first = format!("logical-a-{run}");
    let second = format!("logical-b-{run}");
    let environment = format!("logical-env-{run}");
    for (logical_id, root) in [
        (&first, format!("root-a-{run}")),
        (&second, format!("root-b-{run}")),
    ] {
        let mut row = session(logical_id, "/workspace/a");
        row.root_session_id = root;
        row.environment = EnvironmentRef {
            kind: EnvironmentKind::OpenAiHosted,
            id: Some(environment.clone()),
        };
        store.swarm_upsert_session(row).await.expect("seed session");
        store
            .swarm_append_item(item(logical_id, 1, "i", "t"))
            .await
            .expect("seed item");
        store
            .swarm_put_input(input(logical_id, "input-1", "fp"))
            .await
            .expect("seed receipt");
    }
    store
        .swarm_put_binding(binding(&environment, &first))
        .await
        .expect("seed binding");
    fixture.execute("SELECT 1").await;
    (first, second, environment)
}
