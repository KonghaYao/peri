//! #732: stale open turns, retried terminals and read-side settlement.
//!
//! These tests own a real [`AcpSwarmService`] with a live runtime (in-memory
//! ACP transport) and the persisted rows that a failed terminal write or a lost
//! host leaves behind. The rule under test is the ownership proof: a settlement
//! is allowed only when the runtime's live slot and its in-memory turn are both
//! empty, and a normally closing turn must never be overwritten.

use super::settlement_tests::seed_stale_turn;
use super::*;
use crate::domain::{SessionStatus, TurnStatus};
use crate::store::SwarmTurnRow;

fn update_command() -> crate::service::SessionUpdateCommand {
    crate::service::SessionUpdateCommand {
        model: None,
        mcp_tools: None,
        metadata: crate::service::UpdateField::Keep,
        prompt_cache_options: crate::service::UpdateField::Keep,
        vault_ids: crate::vaults::session::VaultIds::Keep,
    }
}

/// A terminal that could not be written is retried by the next read, and the
/// real outcome (completed) wins over a synthetic `failed` settlement.
#[tokio::test]
async fn a_failed_terminal_write_is_retried_before_the_next_read() {
    let fixture = fixture(false).await;
    open_turn(&fixture.runtime, "req-1", "turn_1").await;
    // Three bounded attempts all fail; the close retains the terminal.
    fixture.store.fail_next_terminal_writes(3);
    fixture
        .log
        .finish_turn("req-1", TurnOutcome::Completed("end_turn".to_owned()))
        .await;

    let row = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .expect("the opening row stays");
    assert_eq!(row.status, TurnStatus::InProgress);
    assert!(!fixture.log.has_open_turn(), "the in-memory turn is closed");

    // The lease would clear the slot after `run_turn`; the test owns it here.
    fixture.runtime.turn.send_replace(None);
    let view = fixture.service.get_session(&logical_id()).await.unwrap();
    assert_eq!(view.status, SessionStatus::Idle);
    assert_eq!(view.state, SessionState::Idle);
    let turn = fixture
        .service
        .get_turn(&logical_id(), "turn_1")
        .await
        .unwrap();
    assert_eq!(turn.status, "completed", "the retained terminal wins");
    assert!(!fixture.store.swarm_has_open_turn(LOGICAL_ID).await.unwrap());
}

/// The next accepted input runs the same reconciliation as a read, so a failed
/// terminal cannot block a new turn.
#[tokio::test]
async fn the_next_input_retries_a_failed_terminal_before_opening_a_new_turn() {
    let fixture = fixture(false).await;
    open_turn(&fixture.runtime, "req-1", "turn_1").await;
    fixture.store.fail_next_terminal_writes(3);
    fixture
        .log
        .finish_turn("req-1", TurnOutcome::Completed("end_turn".to_owned()))
        .await;
    fixture.runtime.turn.send_replace(None);

    let mut input = steer_submission("after-failed-terminal", "next request");
    input.mode = InputMode::Turn;
    fixture
        .service
        .accept_input(&logical_id(), input)
        .await
        .expect("a stale terminal must not block the next input");
    assert_eq!(fixture.handoff.pending(), 1, "a new turn is due");
    let old = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        old.status,
        TurnStatus::Completed,
        "the retained terminal is written before the new turn"
    );
    let new = fixture
        .store
        .swarm_get_turn(
            LOGICAL_ID,
            &crate::domain::turn_id_for_input("after-failed-terminal"),
        )
        .await
        .unwrap()
        .expect("the new turn was reserved");
    assert_eq!(new.status, TurnStatus::Queued);
}

/// An ownerless open turn left by a lost writer is settled on read, and the
/// mutation gate stops answering `session_resume_required` forever.
#[tokio::test]
async fn an_ownerless_open_turn_is_settled_on_read_and_unblocks_mutations() {
    let fixture = fixture(false).await;
    seed_stale_turn(&fixture.store, "turn_stale").await;

    let view = fixture.service.get_session(&logical_id()).await.unwrap();
    assert_eq!(view.status, SessionStatus::Idle);
    assert_eq!(view.state, SessionState::Idle);
    let turn = fixture
        .service
        .get_turn(&logical_id(), "turn_stale")
        .await
        .unwrap();
    assert_eq!(turn.status, "failed");
    assert_eq!(
        turn.error.as_ref().unwrap()["message"],
        json!("the host exited before the turn reached a terminal")
    );

    // update and delete were 502 while the stale row was open.
    let view = fixture
        .service
        .update_session(&logical_id(), update_command())
        .await
        .expect("an ownerless turn must not block an update");
    assert_eq!(view.status, SessionStatus::Idle);
    fixture
        .service
        .delete_session(&logical_id())
        .await
        .expect("an ownerless turn must not block a delete");
}

/// A cancel with no live slot reconciles the stale turn instead of returning a
/// 202 that changes nothing.
#[tokio::test]
async fn a_cancel_settles_an_ownerless_open_turn() {
    let fixture = fixture(false).await;
    seed_stale_turn(&fixture.store, "turn_stale").await;
    let mut cancel = steer_submission("cancel-stale", "cancel");
    cancel.kind = InputKind::Control;
    cancel.mode = InputMode::Turn;

    let accepted = fixture
        .service
        .accept_input(&logical_id(), cancel)
        .await
        .expect("a cancel reconciles the stale turn");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    let turn = fixture
        .service
        .get_turn(&logical_id(), "turn_stale")
        .await
        .unwrap();
    assert_eq!(turn.status, "failed");
}

/// A live turn is never settled by a read, whether its slot or only its
/// in-memory turn is visible.
#[tokio::test]
async fn a_running_turn_is_never_settled_by_a_read() {
    let fixture = fixture(false).await;
    open_turn(&fixture.runtime, "req-1", "turn_live").await;

    let view = fixture.service.get_session(&logical_id()).await.unwrap();
    assert_eq!(view.status, SessionStatus::InProgress);
    assert_eq!(view.turn.request_id.as_deref(), Some("req-1"));
    let row = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_live")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, TurnStatus::InProgress);

    // A turn that started but has no admitted slot yet is still owned by this
    // log and must not be settled either.
    let fixture = super::fixture(false).await;
    fixture
        .log
        .begin_turn("req-2", "turn_open")
        .await
        .expect("turn opens");
    let view = fixture.service.get_session(&logical_id()).await.unwrap();
    assert_eq!(view.status, SessionStatus::InProgress);
    let row = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_open")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, TurnStatus::InProgress);
}

/// Reconciliation must take the session's admission: an acceptance writes its
/// `queued` reservation before the in-memory turn is published, so checking
/// without the lock could settle the row as failed and a later `begin_turn`
/// would expose `failed → in_progress` to pollers.
#[tokio::test]
async fn reconciliation_waits_for_an_acceptance_in_admission() {
    let fixture = fixture(false).await;
    let turn_id = "turn_input_raced";
    let admission = fixture.runtime.admission.lock().await;
    fixture
        .store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: LOGICAL_ID.to_owned(),
            turn_id: turn_id.to_owned(),
            status: TurnStatus::Queued,
            created_at: 100,
            started_at: None,
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await
        .unwrap();

    let id = logical_id();
    let reading = fixture.service.get_session(&id);
    tokio::pin!(reading);
    assert!(
        futures::poll!(&mut reading).is_pending(),
        "reconciliation must wait for the acceptance's admission"
    );
    // Finish the acceptance under the same admission: the user item publishes
    // the in-memory turn that owns the pushed-before-202 reservation.
    fixture
        .log
        .record_user_input(Some("raced"), "hello")
        .await
        .unwrap();
    drop(admission);
    reading.await.unwrap();

    let row = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, turn_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.status,
        TurnStatus::Queued,
        "a reservation owned by an acceptance must not be settled"
    );
}
