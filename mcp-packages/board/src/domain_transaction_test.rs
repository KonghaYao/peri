//! Persistence, recovery and atomicity across the SDK and private tables.
use super::{large_plan, outcome, scope, Board, Domain};
use serde_json::json;

#[tokio::test]
async fn plan_isolated_and_receipts_survive_restart() {
    let mut b = Board::new().await;
    // Sharing the project database no longer requires exclusive ownership.
    let other = Domain::open(b.dir.path()).await.unwrap();
    other.shutdown().await.unwrap();
    let tasks = json!([{"key":"build","text":"build the release","for":"alice"}]);
    let published = b.create(tasks.clone()).await;
    let id = &published[0]["id"];
    let claim = json!({"taskId":id,"claimId":"first"});
    let held = b.ok("BoardClaim", claim.clone()).await;
    assert_eq!(held["actor"], "alice");
    assert!(!held.to_string().contains("token"));
    b = b.reopen().await;
    assert_eq!(b.create(tasks).await[0]["id"], *id);
    assert_eq!(
        b.ok("BoardClaim", claim.clone()).await["epoch"],
        held["epoch"]
    );
    let wrong = scope("secondary", claim);
    assert!(b
        .app
        .call("BoardClaim", &wrong, "coordinator")
        .await
        .is_err());
    let ticket = json!({"taskId":id,"claimId":"first","epoch":held["epoch"]});
    let mut stale = ticket.clone();
    stale["epoch"] = json!(0);
    assert!(b.request("BoardRenew", stale).await.is_err());
    b.ok("BoardRenew", ticket.clone()).await;
    let settled = b.complete(&ticket, "artifact 1").await;
    b = b.reopen().await;
    assert_eq!(settled, b.complete(&ticket, "artifact 1").await);
    assert!(b
        .request("BoardResult", outcome(&ticket, "different"))
        .await
        .is_err());
    let thread = b
        .ok("BoardStatus", json!({"view":"thread","taskId":id}))
        .await;
    assert_eq!(thread["messages"].as_array().unwrap().len(), 1);
    assert_eq!(thread["messages"][0]["actor"], "alice");
    assert_eq!(thread["messages"][0]["labels"]["run"], "run-1");
    let summary = b.ok("BoardStatus", json!({})).await;
    assert_eq!(summary["counts"]["completed"], 1);
    assert!(b
        .request("BoardControl", json!({"action":"reopen","taskId":id}))
        .await
        .is_err());
    assert!(b
        .request(
            "BoardPlan",
            json!({"requestId":"r1","tasks":[{"key":"build","text":"changed"}]})
        )
        .await
        .is_err());
}

#[tokio::test]
async fn graph_cycle_across_batch_boundary_has_no_partial_side_effect() {
    let b = Board::new().await;
    let mut rows: Vec<_> = (0..101)
        .map(|n| json!({"key":n.to_string(),"text":"migrate"}))
        .collect();
    rows[0]["needs"] = json!([{"key":"100"}]);
    rows[100]["needs"] = json!([{"key":"0"}]);
    let request = json!({"requestId":"r1","tasks":rows});
    assert!(b.request("BoardPlan", request).await.is_err());
    assert!(b.journal().await.plans.is_empty());
    assert!(b
        .app
        .client("coordinator")
        .tasks("work")
        .await
        .unwrap()
        .tasks
        .is_empty());
    rows[0]["needs"] = json!([]);
    let tasks = b.create(json!(rows)).await;
    assert_eq!(tasks[100]["needs"], json!([tasks[0]["id"]]));
}

// Fail at SQLite COMMIT, after the SDK has staged its candidate and the
// host callback has finished. The same database is used again for retry.
async fn reject_commit(b: &Board, name: &str, args: serde_json::Value, after: usize) {
    b.app
        .transact(move |_, tx| {
            tx.db.execute_batch(&format!(
                "CREATE TABLE test_parent(id INTEGER PRIMARY KEY);
                 CREATE TABLE test_child(
                     id INTEGER REFERENCES test_parent(id) DEFERRABLE INITIALLY DEFERRED
                 );
                 CREATE TRIGGER test_abort AFTER INSERT ON board_events
                 WHEN NEW.seq > {after}
                 BEGIN INSERT INTO test_child VALUES (1); END;"
            ))?;
            Ok(())
        })
        .await
        .unwrap();
    let err = b.request(name, args).await.unwrap_err();
    assert!(
        matches!(&err, crate::domain::DomainError::Board(e)
            if e.code == "commit_failed" && e.message.contains("FOREIGN KEY")),
        "{err}"
    );
    b.app
        .transact(|_, tx| {
            tx.db.execute_batch(
                "DROP TRIGGER test_abort;
                 DROP TABLE test_child;
                 DROP TABLE test_parent;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelled_or_closing_admitted_transaction_does_not_leak_the_gate() {
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::Duration,
    };
    let b = Board::new().await;
    let started = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicBool::new(false));
    let start = started.clone();
    let run = active.clone();
    let dropped = tokio::time::timeout(
        Duration::from_millis(40),
        b.app.transact(move |_, _| {
            start.store(true, Ordering::SeqCst);
            run.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
            run.store(false, Ordering::SeqCst);
            Ok(())
        }),
    )
    .await;
    assert!(dropped.is_err());
    // Dropping the caller does not release a gate held by an admitted blocking
    // transaction; the next caller waits for it to drain instead of overlapping.
    let next = tokio::time::timeout(Duration::from_secs(2), b.app.transact(|_, _| Ok(42)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next, 42);
    assert!(started.load(Ordering::SeqCst));
    assert!(!active.load(Ordering::SeqCst));
    // Shutdown waits for the gate, is idempotent, and rejects further work.
    b.app.shutdown().await.unwrap();
    b.app.shutdown().await.unwrap();
    let error = b.app.transact(|_, _| Ok(())).await.unwrap_err();
    assert!(error.to_string().contains("board is closed"), "{error}");
}

#[tokio::test]
async fn failed_large_plan_commit_never_exposes_a_partial_batch() {
    let b = Board::new().await;
    let publish = json!({"requestId":"r1","tasks":large_plan()});
    // Each root posts at least two events. Inject the error late enough
    // to detect separately committed batches before the failing write.
    reject_commit(&b, "BoardPlan", publish, 400).await;
    assert_eq!(b.ok("BoardStatus", json!({})).await["counts"]["total"], 0);
    let b = b.reopen().await;
    assert!(b.journal().await.plans.is_empty());
    assert!(b
        .app
        .client("coordinator")
        .tasks("work")
        .await
        .unwrap()
        .tasks
        .is_empty());
    assert_eq!(b.poll().await["tasks"], json!([]));
    let rows = b.create(large_plan()).await;
    assert_eq!(rows.as_array().unwrap().len(), 206);
    let b = b.reopen().await;
    assert_eq!(b.create(large_plan()).await[205]["id"], rows[205]["id"]);
    assert_eq!(b.ok("BoardStatus", json!({})).await["counts"]["total"], 206);
}

#[tokio::test]
async fn failed_claim_commit_preserves_the_epoch_and_claim_key() {
    let b = Board::new().await;
    let rows = b.create(json!([{"key":"a","text":"prepare"}])).await;
    let req = json!({"taskId":rows[0]["id"],"claimId":"one"});
    reject_commit(&b, "BoardClaim", req.clone(), 0).await;
    assert_eq!(b.poll().await["leases"], json!([]));
    let b = b.reopen().await;
    assert!(b.journal().await.claims.is_empty());
    assert_eq!(b.poll().await["tasks"][0]["id"], rows[0]["id"]);
    assert_eq!(b.ok("BoardClaim", req).await["epoch"], 1);
    let journal = b.journal().await;
    assert_eq!(journal.claims.len(), 1);
    assert!(journal.claims.values().next().unwrap().proof.is_some());
}

#[tokio::test]
async fn plan_cancellation_rolls_back_with_its_lease_revocations() {
    let b = Board::new().await;
    let tasks = b
        .create(json!([{"key":"first","text":"a"},{"key":"second","text":"b"}]))
        .await;
    let ticket = b.claim(&tasks[0]).await;
    let stop = json!({"action":"cancelPlan","taskId":tasks[0]["id"],"reason":"stop"});
    reject_commit(&b, "BoardControl", stop.clone(), 0).await;
    let b = b.reopen().await;
    let poll = b.poll().await;
    assert_eq!(poll["leases"][0]["taskId"], ticket["taskId"]);
    assert_eq!(poll["tasks"][0]["id"], tasks[1]["id"]);
    b.ok("BoardRenew", ticket.clone()).await;
    let ack = b.ok("BoardControl", stop.clone()).await;
    assert_eq!(ack["canceled"], 2);
    let b = b.reopen().await;
    assert_eq!(b.ok("BoardControl", stop).await, ack);
    assert!(b.request("BoardRenew", ticket.clone()).await.is_err());
    assert!(b
        .request("BoardResult", outcome(&ticket, "late"))
        .await
        .is_err());
    assert!(b
        .request(
            "BoardClaim",
            json!({"taskId":tasks[1]["id"],"claimId":"denied"})
        )
        .await
        .is_err());
    assert_eq!(b.poll().await["active"], false);
    assert_eq!(
        b.ok("BoardStatus", json!({})).await["counts"]["canceled"],
        2
    );
}

#[tokio::test]
async fn settlement_evidence_and_follow_ups_share_the_commit_and_replay_once() {
    let b = Board::new().await;
    let rows = b
        .create(json!([
            {"key":"a","text":"investigate","for":"alice","labels":{"delegate":"research"}}
        ]))
        .await;
    let lease = b.claim(&rows[0]).await;
    let mut req = outcome(&lease, "evidence");
    req["followUps"] = json!([{"target":"self","text":"check the changelog"}]);
    let thread = json!({"view":"thread","taskId":lease["taskId"]});
    reject_commit(&b, "BoardResult", req.clone(), 0).await;
    assert_eq!(
        b.ok("BoardStatus", thread.clone()).await["messages"],
        json!([])
    );
    let b = b.reopen().await;
    let counts = b.ok("BoardStatus", json!({})).await["counts"].clone();
    assert_eq!(counts["total"], 1);
    assert_eq!(counts["claimed"], 1);
    assert_eq!(
        b.ok("BoardStatus", thread.clone()).await["messages"],
        json!([])
    );
    let durable = b.journal().await;
    let attempt = durable.claims.values().next().unwrap();
    assert!(attempt.proof.is_some() && attempt.settlement.is_none());
    b.ok("BoardRenew", lease.clone()).await;
    let ack = b.ok("BoardResult", req.clone()).await;
    // Lose the response after the successful commit, then retry on a fresh host.
    let b = b.reopen().await;
    assert_eq!(b.ok("BoardResult", req).await, ack);
    assert!(b
        .request("BoardResult", outcome(&lease, "evidence"))
        .await
        .is_err());
    let page = b.ok("BoardStatus", thread).await;
    assert_eq!(page["messages"].as_array().unwrap().len(), 1);
    assert_eq!(page["messages"][0]["text"], "evidence");
    let poll = b.poll().await;
    assert_eq!(poll["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(poll["tasks"][0]["kind"], "research");
    let durable = b.journal().await;
    let settled = durable.claims.values().next().unwrap();
    assert!(settled.proof.is_none() && settled.settlement.is_some());
    assert_eq!(settled.outcome, Some(rs_board::TaskState::Completed));
}
