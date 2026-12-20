use super::*;
use crate::factory::COORDINATOR;
use serde_json::{json, Value};
use std::{fs, time::Duration};
use tempfile::TempDir;

fn bind(temp: &TempDir, name: &str) -> BoardInstanceInput {
    let root = temp.path().join(name);
    fs::create_dir_all(&root).unwrap();
    BoardInstanceInput::with_storage(root, "shared".into(), Some(temp.path().join("private")))
}

async fn call(project: &Project, name: &str, mut args: Value) -> Value {
    args["_session"] = json!("shared");
    project.domain.call(name, &args, COORDINATOR).await.unwrap()
}

async fn run_workers(project: Arc<Project>, label: &str) -> Vec<String> {
    let tasks: Vec<Value> = (0..16)
        .map(|n| json!({"key":format!("item-{n}"), "text":format!("{label}-{n}")}))
        .collect();
    let plan = call(
        &project,
        "BoardPlan",
        json!({"requestId":"same", "tasks":tasks}),
    )
    .await;
    let ids = plan["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let mut workers = tokio::task::JoinSet::new();
    let ready = Arc::new(tokio::sync::Barrier::new(ids.len() + 1));
    let start = Arc::new(tokio::sync::Barrier::new(ids.len() + 1));
    for id in &ids {
        let (id, project, ready, start) =
            (id.clone(), project.clone(), ready.clone(), start.clone());
        let result = label.repeat(800);
        workers.spawn(async move {
            let mut ticket = json!({"taskId":id, "claimId": format!("claim-{id}")});
            let claim = call(&project, "BoardClaim", ticket.clone()).await;
            ticket["epoch"] = claim["epoch"].clone();
            ready.wait().await;
            start.wait().await;
            call(&project, "BoardRenew", ticket.clone()).await;
            ticket["result"] = json!(result);
            ticket["status"] = json!("completed");
            ticket["runId"] = json!("same-run");
            assert_eq!(
                call(&project, "BoardResult", ticket).await["accepted"],
                true
            );
        });
    }
    ready.wait().await;
    assert_eq!(
        call(&project, "BoardStatus", json!({})).await["counts"]["claimed"],
        16
    );
    start.wait().await;
    while let Some(result) = workers.join_next().await {
        result.unwrap();
    }
    ids
}

#[tokio::test]
async fn machine_database_isolates_two_workspaces_across_close_and_reopen() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("private");
    let old = home.join("boards/old-project");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("receipts.json"), "not a journal").unwrap();
    let a = bind(&temp, "alpha");
    let alias = bind(&temp, "alpha/.");
    let b = bind(&temp, "beta");
    let first = a.project().await.unwrap();
    assert!(Arc::ptr_eq(&first, &alias.project().await.unwrap()));
    alias.close().await.unwrap();
    let second = b.project().await.unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    let (left, right) = tokio::time::timeout(std::time::Duration::from_secs(40), async {
        tokio::join!(run_workers(first, "alpha"), run_workers(second, "beta"))
    })
    .await
    .unwrap();
    assert_eq!(left, right);
    a.close().await.unwrap();
    b.close().await.unwrap();
    assert_eq!(
        fs::read_to_string(old.join("receipts.json")).unwrap(),
        "not a journal"
    );
    let paths = fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(paths.len(), 2, "{paths:?}");
    assert!(home.join("board.sqlite").is_file());
    for label in ["alpha", "beta"] {
        let input = bind(&temp, label);
        let project = input.project().await.unwrap();
        let page = call(
            &project,
            "BoardStatus",
            json!({"view":"tasks","planId":"same"}),
        )
        .await;
        assert_eq!(page["counts"]["completed"], 16);
        let result = call(
            &project,
            "BoardStatus",
            json!({"view":"result","taskId":left[0],"epoch":1}),
        )
        .await;
        assert_eq!(result["result"], label.repeat(800));
        drop(project);
        input.close().await.unwrap();
    }
}

#[tokio::test]
async fn losing_a_close_response_cannot_strand_answer_reservations_or_reconnect() {
    let temp = TempDir::new().unwrap();
    let old = bind(&temp, "workspace");
    let fresh = bind(&temp, "workspace");
    let project = old.project().await.unwrap();
    assert!(Arc::ptr_eq(&project, &fresh.project().await.unwrap()));
    let mut state = project.state.lock().await;
    assert!(state.reserve_answer("alice", "already-acked", &old.0));
    // The ACK was durable but its caller did not get a chance to unreserve.
    assert!(state.answering().is_empty());
    assert!(state.reserve_answer("alice", "other", &old.0));

    let closing = old.clone();
    let response = tokio::spawn(async move { closing.close().await });
    while old.0.ensure_open().is_ok() {
        tokio::task::yield_now().await;
    }
    response.abort();
    drop(state);
    // The close task holds the view lock until it finishes cleanup.
    assert!(old.project().await.is_err());
    let state = project.state.lock().await;
    assert!(state.answers.is_empty());
    drop(state);
    drop(project);
    fresh.close().await.unwrap();
    // Reconnecting after close opens the same workspace project again.
    let reconnected = bind(&temp, "workspace");
    let project = reconnected.project().await.unwrap();
    assert!(project.domain.transact(|_, _| Ok(())).await.is_ok());
    drop(project);
    reconnected.close().await.unwrap();
}

#[tokio::test]
async fn a_fresh_view_replaces_a_stopped_project_without_reviving_the_old_one() {
    let temp = TempDir::new().unwrap();
    let old = bind(&temp, "workspace");
    let fresh = bind(&temp, "workspace");
    let stopped = old.project().await.unwrap();
    stopped.domain.shutdown().await.unwrap();
    let active = fresh.project().await.unwrap();
    assert!(!Arc::ptr_eq(&stopped, &active));
    let error = stopped.domain.transact(|_, _| Ok(())).await.unwrap_err();
    assert!(error.to_string().contains("board is closed"), "{error}");
    drop(stopped);
    old.close().await.unwrap();
    assert!(active.domain.transact(|_, _| Ok(())).await.is_ok());
    drop(active);
    fresh.close().await.unwrap();
}

#[tokio::test]
async fn cancelled_blocked_transaction_drains_on_close_and_allows_reconnect() {
    let temp = TempDir::new().unwrap();
    let input = bind(&temp, "workspace");
    let project = input.project().await.unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let dropped = tokio::time::timeout(
        Duration::from_millis(40),
        project.domain.transact(move |_, _| {
            let _ = started_tx.send(());
            release_rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| crate::domain::invalid("release timeout"))?;
            Ok(())
        }),
    )
    .await;
    assert!(dropped.is_err());
    tokio::time::timeout(Duration::from_secs(2), started_rx)
        .await
        .unwrap()
        .unwrap();
    drop(project);
    let closing = input.clone();
    let close_task = tokio::spawn(async move { closing.close().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !close_task.is_finished(),
        "close must wait for the admitted transaction to drain"
    );
    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), close_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(input.project().await.is_err());
    let fresh = bind(&temp, "workspace");
    let next = fresh.project().await.unwrap();
    assert!(next.domain.transact(|_, _| Ok(())).await.is_ok());
    drop(next);
    fresh.close().await.unwrap();
}

#[tokio::test]
async fn another_project_connection_commit_wakes_local_updates_without_duplicates() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("board.sqlite");
    let first = Project::open(Arc::new(ProjectSlot::default()), &path, "shared")
        .await
        .unwrap();
    let second = Project::open(Arc::new(ProjectSlot::default()), &path, "shared")
        .await
        .unwrap();
    // Let initialization commits from either connection settle first.
    loop {
        let before = *first.updates.borrow();
        tokio::time::sleep(Duration::from_millis(250)).await;
        if *first.updates.borrow() == before {
            break;
        }
    }
    let mut changes = first.updates.subscribe();
    let before = *changes.borrow();
    call(
        &second,
        "BoardPlan",
        json!({"requestId":"cross","tasks":[{"key":"one","text":"shared across connections"}]}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while *changes.borrow() <= before {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("cross-connection commit must wake local updates");
    let after = *changes.borrow();
    assert!(after > before);
    let status = call(&first, "BoardStatus", json!({})).await;
    assert_eq!(status["counts"]["total"], 1);
    let revision: u64 = first
        .domain
        .transact(|_, tx| {
            Ok(tx.db.query_row(
                "SELECT revision FROM board_state WHERE board_id=?1",
                ["shared"],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(revision > 0);
    // No further external commits: no local write and no extra broadcast.
    let mut quiet = first.updates.subscribe();
    let stable = *quiet.borrow();
    assert!(
        tokio::time::timeout(Duration::from_millis(350), quiet.changed())
            .await
            .is_err()
    );
    assert_eq!(*first.updates.borrow(), stable);
    first.domain.shutdown().await.unwrap();
    second.domain.shutdown().await.unwrap();
}
