use super::{Domain, Result};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Board {
    app: Domain,
    dir: TempDir,
}

fn scope(session: &str, mut request: Value) -> Value {
    request["_session"] = json!(session);
    request["_employees"] = json!(["alice", "bob"]);
    request
}

impl Board {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let app = Domain::open(dir.path()).await.unwrap();
        Self { app, dir }
    }

    async fn reopen(self) -> Self {
        let Self { app, dir } = self;
        app.shutdown().await.unwrap();
        drop(app);
        let app = Domain::open(dir.path()).await.unwrap();
        Self { app, dir }
    }

    async fn request(&self, name: &str, args: Value) -> Result<Value> {
        self.app
            .call(name, &scope("primary", args), "coordinator")
            .await
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        self.request(name, args).await.unwrap()
    }

    async fn create(&self, tasks: Value) -> Value {
        self.ok("BoardPlan", json!({"requestId":"r1","tasks":tasks}))
            .await["tasks"]
            .take()
    }

    async fn poll(&self) -> Value {
        self.ok("BoardPoll", json!({})).await
    }

    async fn claim(&self, task: &Value) -> Value {
        let mut req = json!({"taskId":task["id"],"claimId":format!("claim-{}",task["id"])});
        let lease = self.ok("BoardClaim", req.clone()).await;
        req["epoch"] = lease["epoch"].clone();
        req
    }

    async fn complete(&self, ticket: &Value, report: &str) -> Value {
        self.ok("BoardResult", outcome(ticket, report)).await
    }
}

struct DeliveryBoard {
    board: Board,
    factory: crate::factory::Factory,
}

impl DeliveryBoard {
    async fn new() -> Self {
        let board = Board::new().await;
        let factory = crate::factory::Factory::open(board.dir.path())
            .await
            .unwrap();
        Self { board, factory }
    }

    async fn poll(&mut self) -> Value {
        let mut page = self.board.ok("BoardPoll", json!({})).await;
        self.factory
            .poll(&self.board.app, "primary", &mut page)
            .await
            .unwrap();
        page
    }

    async fn ack(&mut self, delivery: &Value) {
        self.factory
            .ack(&self.board.app, "primary", &json!({"id": delivery["id"]}))
            .await
            .unwrap();
    }

    async fn settle(&self, ticket: &Value, status: &str, result: &str) {
        let mut request = ticket.clone();
        request["runId"] = json!("run-1");
        request["status"] = json!(status);
        request["result"] = json!(result);
        self.board.ok("BoardResult", request).await;
    }
}

fn outcome(ticket: &Value, report: &str) -> Value {
    let mut request = ticket.clone();
    request["runId"] = json!("run-1");
    request["status"] = json!("completed");
    request["result"] = json!(report);
    request
}

#[tokio::test]
async fn plan_isolated_and_receipts_survive_restart() {
    let mut b = Board::new().await;
    assert!(Domain::open(b.dir.path()).await.is_err());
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
async fn bad_graph_rejected_before_first_batch() {
    let b = Board::new().await;
    for tasks in [
        json!([{"key":"x","text":"bad","needs":[{"key":"x"}]}]),
        json!([{"key":"x","text":"bad","needs":[{"missing":true}]}]),
        json!([{"key":"x","text":"bad","needs":[{"key":"missing"}]}]),
        json!([{"key":"x","text":"bad","labels":{"peri.session":"another"}}]),
        json!([{"key":"x","text":"bad","for":"unknown"}]),
        json!([{"key":"x","text":"bad","needs":(0..21).map(|i|json!({"key":i.to_string()})).collect::<Vec<_>>()}]),
    ] {
        assert!(b
            .request("BoardPlan", json!({"requestId":"r1","tasks":tasks}))
            .await
            .is_err());
    }
    assert!(b
        .app
        .client("coordinator")
        .tasks("work")
        .await
        .unwrap()
        .tasks
        .is_empty());
}

#[tokio::test]
async fn review_rejection_never_unblocks_integration() {
    let b = Board::new().await;
    let tasks=b.create(json!([
        {"key":"verify","text":"independent","for":"alice","needs":[{"key":"work"}],"labels":{"kind":"review"}},
        {"key":"work","text":"implement","for":"alice"},
        {"key":"final","text":"integrate","needs":[{"key":"verify"}]}
    ])).await;
    let id = &tasks[0]["id"];
    let work = b.claim(&tasks[1]).await;
    b.complete(&work, "revision a").await;
    let poll = b.poll().await;
    assert_eq!(poll["tasks"], json!([]));
    assert_eq!(poll["deliveries"].as_array().unwrap().len(), 1);
    b.ok(
        "BoardControl",
        json!({"action":"assign","taskId":id,"for":"bob"}),
    )
    .await;
    let review = b.claim(&tasks[0]).await;
    let rejected = b.complete(&review, "PASSABLE but incorrect").await;
    assert_eq!(rejected["state"], "blocked");
    assert_eq!(b.poll().await["tasks"], json!([]));
    let fix=b.ok("BoardPlan",json!({"requestId":"fix","tasks":[{"key":"fix","text":"fix","needs":[tasks[1]["id"]]}]})).await;
    let repair = &fix["tasks"][0];
    b.ok(
        "BoardControl",
        json!({"action":"needs","taskId":id,"needs":[tasks[1]["id"],repair["id"]]}),
    )
    .await;
    b.ok("BoardControl", json!({"action":"unblock","taskId":id}))
        .await;
    b.complete(&b.claim(repair).await, "revision b").await;
    let mut renewal = review.clone();
    renewal["claimId"] = json!("new-review");
    let next = b.ok("BoardClaim", renewal.clone()).await;
    assert_eq!(next["epoch"], 2);
    assert!(next["prompt"].as_str().unwrap().contains("revision b"));
    renewal["epoch"] = json!(2);
    assert_eq!(
        b.complete(&renewal, "PASS checked version b").await["state"],
        "completed"
    );
    assert_eq!(b.poll().await["tasks"][0]["id"], tasks[2]["id"]);
}

#[tokio::test]
async fn pause_and_cancel_fence_old_attempts() {
    let b = Board::new().await;
    let t = b
        .create(json!([{"key":"a","text":"first"},{"key":"b","text":"second"}]))
        .await;
    let id = &t[0]["id"];
    b.ok("BoardControl", json!({"action":"pause","taskId":id}))
        .await;
    let req = json!({"taskId":id,"claimId":"disallowed"});
    assert!(b.request("BoardClaim", req).await.is_err());
    assert_eq!(b.poll().await["tasks"], json!([]));
    b.ok("BoardControl", json!({"action":"resume","taskId":id}))
        .await;
    let lease = b.claim(&t[0]).await;
    assert_eq!(b.poll().await["tasks"][0]["id"], t[1]["id"]);
    assert!(b
        .request(
            "BoardControl",
            json!({"action":"assign","taskId":id,"for":"alice"})
        )
        .await
        .is_err());
    b.ok(
        "BoardControl",
        json!({"action":"cancel","taskId":id,"reason":"superseded"}),
    )
    .await;
    assert!(b.request("BoardRenew", lease.clone()).await.is_err());
    assert!(b
        .request("BoardResult", outcome(&lease, "late"))
        .await
        .is_err());
    assert_eq!(b.poll().await["tasks"][0]["id"], t[1]["id"]);
}

#[tokio::test]
async fn racing_for_one_task_only_admits_one_attempt() {
    let b = Board::new().await;
    let task = b.create(json!([{"key":"a","text":"first"}])).await;
    let claim = |k: &str| b.request("BoardClaim", json!({"taskId":task[0]["id"],"claimId":k}));
    let (one, two) = tokio::join!(claim("one"), claim("two"));
    assert_ne!(one.is_ok(), two.is_ok());
    assert_eq!(b.poll().await["leases"].as_array().unwrap().len(), 1);
}

fn large_plan() -> Value {
    let mut rows = Vec::new();
    let mut groups = Vec::new();
    for group in 0..5 {
        let mut checks = Vec::new();
        for n in 0..20 {
            let key = format!("m-{}", group * 20 + n);
            let review = format!("verify-{key}");
            rows.push(json!({"key":key,"text":"Migrate a single module"}));
            rows.push(json!({"key":review,"text":"Independently check the module",
                "needs":[{"key":key}],"labels":{"kind":"review"}}));
            checks.push(json!({"key":review}));
        }
        let key = format!("group-{group}");
        rows.push(json!({"key":key,"text":"Collect verified results","needs":checks,"labels":{"kind":"research"}}));
        groups.push(json!({"key":key}));
    }
    rows.push(json!({"key":"final","text":"Final verification","needs":groups,"labels":{"kind":"review"}}));
    Value::Array(rows)
}

#[tokio::test]
async fn large_graph_roundtrip_counts_pages_and_cross_batch_ids() {
    let b = Board::new().await;
    let all = b.create(large_plan()).await;
    assert_eq!(all.as_array().unwrap().len(), 206);
    let page = b
        .ok("BoardStatus", json!({"view":"tasks","limit":200}))
        .await;
    assert_eq!(page["counts"]["total"], 206);
    assert_eq!(page["counts"]["waiting"], 106);
    assert_eq!(page["counts"]["ready"], 100);
    let end = b
        .ok(
            "BoardStatus",
            json!({"view":"tasks","cursor":page["cursor"]}),
        )
        .await;
    assert_eq!(end["tasks"].as_array().unwrap().len(), 6);
    assert_eq!(end["cursor"], "");
    let groups: Vec<_> = (0..5).map(|i| all[40 + 41 * i]["id"].clone()).collect();
    assert_eq!(all[205]["needs"], json!(groups));
    assert_eq!(b.create(large_plan()).await[205]["id"], all[205]["id"]);
}

#[tokio::test]
async fn tasks_status_filters_by_plan_id() {
    let b = Board::new().await;
    let first = b
        .create(json!([
            {"key":"a","text":"first plan one"},
            {"key":"b","text":"first plan two"}
        ]))
        .await;
    let second = b
        .ok(
            "BoardPlan",
            json!({"requestId":"r2","tasks":[{"key":"c","text":"second plan"}]}),
        )
        .await;
    let first_ids: Vec<_> = first
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    let page = b
        .ok("BoardStatus", json!({"view":"tasks","planId":"r1"}))
        .await;
    assert_eq!(page["counts"]["total"], 2);
    let ids: Vec<_> = page["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, first_ids);
    assert!(page["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["planId"] == "r1"));
    let other = b
        .ok("BoardStatus", json!({"view":"tasks","planId":"r2"}))
        .await;
    assert_eq!(other["counts"]["total"], 1);
    assert_eq!(other["tasks"][0]["id"], second["tasks"][0]["id"]);
    let missing = b
        .ok("BoardStatus", json!({"view":"tasks","planId":"missing"}))
        .await;
    assert_eq!(missing["counts"]["total"], 0);
    assert_eq!(missing["tasks"], json!([]));
    assert_eq!(missing["cursor"], "");
    let all = b.ok("BoardStatus", json!({"view":"tasks"})).await;
    assert_eq!(all["counts"]["total"], 3);
    assert_eq!(all["tasks"].as_array().unwrap().len(), 3);
    let summary = b
        .ok("BoardStatus", json!({"view":"summary","planId":"missing"}))
        .await;
    assert_eq!(summary["counts"]["total"], 3);
    assert!(b
        .request("BoardStatus", json!({"view":"tasks","planId":""}))
        .await
        .is_err());
}

#[tokio::test]
async fn tasks_status_plan_id_composes_with_state_and_cursor() {
    let b = Board::new().await;
    let rows = b
        .create(json!([
            {"key":"a","text":"ready one"},
            {"key":"b","text":"finished"},
            {"key":"c","text":"ready two"}
        ]))
        .await;
    let other = b
        .ok(
            "BoardPlan",
            json!({"requestId":"r2","tasks":[{"key":"d","text":"other plan"}]}),
        )
        .await;
    let finished = b.claim(&rows[1]).await;
    b.complete(&finished, "done").await;
    let completed = b
        .ok(
            "BoardStatus",
            json!({"view":"tasks","planId":"r1","state":"completed"}),
        )
        .await;
    assert_eq!(completed["counts"]["total"], 3);
    assert_eq!(completed["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(completed["tasks"][0]["id"], rows[1]["id"]);
    let first = b
        .ok(
            "BoardStatus",
            json!({"view":"tasks","planId":"r1","state":"ready","limit":1}),
        )
        .await;
    let first_id = first["tasks"][0]["id"].as_str().unwrap().to_owned();
    assert_ne!(first["cursor"], "");
    let rest = b
        .ok(
            "BoardStatus",
            json!({"view":"tasks","planId":"r1","state":"ready","limit":1,"cursor":first["cursor"]}),
        )
        .await;
    assert_eq!(rest["cursor"], "");
    let mut seen = vec![
        first_id,
        rest["tasks"][0]["id"].as_str().unwrap().to_owned(),
    ];
    seen.sort();
    let mut expected = vec![
        rows[0]["id"].as_str().unwrap().to_owned(),
        rows[2]["id"].as_str().unwrap().to_owned(),
    ];
    expected.sort();
    assert_eq!(seen, expected);
    assert!(!seen.contains(&other["tasks"][0]["id"].as_str().unwrap().to_owned()));
}

#[tokio::test]
async fn sixteen_contractor_slots_cap_parallel_implementations() {
    let b = Board::new().await;
    let tasks = b
        .create(Value::Array(
            (0..17)
                .map(|n| json!({"key":n.to_string(),"text":"implement"}))
                .collect(),
        ))
        .await;
    let mut claimed = Vec::new();
    for n in 0..16 {
        claimed.push(b.claim(&tasks[n]).await);
    }
    let denied = json!({"taskId":tasks[16]["id"],"claimId":"excess"});
    assert!(b.request("BoardClaim", denied.clone()).await.is_err());
    assert_eq!(b.poll().await["leases"].as_array().unwrap().len(), 16);
    b.ok("BoardRelease", claimed[0].clone()).await;
    b.ok("BoardClaim", denied).await;
}

#[tokio::test]
#[ignore = "real SQLite write and renewal soak across 206 tasks"]
async fn execute_all_206_tasks_and_deliver_once() {
    let mut b = Board::new().await;
    let all = b.create(large_plan()).await;
    let mut completed = 0;
    for group in 0..5 {
        let start = group * 41;
        for n in 0..20 {
            let ticket = b.claim(&all[start + 2 * n]).await;
            b.complete(&ticket, "candidate evidence").await;
            completed += 1;
        }
        for n in (0..20).step_by(16) {
            let mut batch = vec![];
            for i in n..(n + 16).min(20) {
                batch.push(b.claim(&all[start + 2 * i + 1]).await);
            }
            for ticket in batch {
                b.complete(&ticket, "PASS checked candidate").await;
                completed += 1;
            }
        }
        let ticket = b.claim(&all[start + 40]).await;
        b.complete(&ticket, "collected checks").await;
        completed += 1;
        assert_eq!(b.poll().await["deliveries"], json!([]));
        if group == 2 {
            b = b.reopen().await;
        }
    }
    let ticket = b.claim(&all[205]).await;
    b.complete(&ticket, "PASS all groups verified").await;
    completed += 1;
    let poll = b.poll().await;
    assert_eq!(completed, 206);
    assert_eq!(poll["active"], false);
    assert_eq!(poll["tasks"], json!([]));
    assert_eq!(poll["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(
        b.ok("BoardStatus", json!({})).await["counts"]["completed"],
        206
    );
    b = b.reopen().await;
    assert_eq!(b.poll().await["deliveries"], poll["deliveries"]);
}

#[tokio::test]
async fn partial_plan_remains_unclaimable_until_replayed() {
    use super::journal::{Journal, Pending, Plan};
    let mut b = Board::new().await;
    let rows: Vec<_> = (0..206)
        .map(|n| {
            json!({
                "key":n.to_string(), "text":"survey", "for":null, "needs":[],
                "labels":{"peri.key":n.to_string(), "plan":"r1", "peri.session":"primary",
                          "kind":"research", "employment":"contractor"}
            })
        })
        .collect();
    let mut journal = Journal::default();
    let id = super::key(&["primary", "r1"]);
    journal.plans.insert(
        id.clone(),
        Plan {
            digest: "test".to_owned(),
            dispatch: Default::default(),
            pending: Some(Pending {
                channel: "work".to_owned(),
                session: "primary".to_owned(),
                request: "r1".to_owned(),
                rows: rows.clone(),
            }),
        },
    );
    b.app.files.write(&journal).await.unwrap();
    // Simulate a crash after a successful second commit, before the third.
    let mut first = Value::Null;
    for (index, batch) in rows.chunks(100).take(2).enumerate() {
        let payload = json!({"channel":"work","id":format!("peri-{id}-{index}"),"tasks":batch});
        let receipt = b
            .app
            .client("coordinator")
            .send("/tasks/batch", payload)
            .await
            .unwrap();
        if index == 0 {
            first = receipt["tasks"][0]["id"].clone();
        }
    }
    assert_eq!(b.ok("BoardStatus", json!({})).await["counts"]["total"], 0);
    assert!(b
        .request("BoardClaim", json!({"taskId":first,"claimId":"too-early"}))
        .await
        .is_err());
    b = b.reopen().await;
    let poll = b.poll().await;
    assert_eq!(poll["tasks"].as_array().unwrap().len(), 206);
    assert_eq!(poll["tasks"][0]["id"], first);
    assert_eq!(b.ok("BoardStatus", json!({})).await["counts"]["total"], 206);
    assert!(b.app.files.read().await.unwrap().plans[&id]
        .pending
        .is_none());
}

#[tokio::test]
async fn only_non_review_employee_receives_project_history() {
    let b = Board::new().await;
    let rows = b
        .create(json!([
            {"key":"first","text":"review API","for":"alice"},
            {"key":"again","text":"continue work","for":"alice"},
            {"key":"fresh","text":"fresh review","for":"alice","labels":{"kind":"review"}},
            {"key":"outsider","text":"independent check","labels":{"kind":"research"}},
            {"key":"other","text":"separate work","for":"bob"}
        ]))
        .await;
    let initial = b.claim(&rows[0]).await;
    b.complete(&initial, "preserve v2 endpoints").await;
    for i in 1..5 {
        let mut req = json!({"taskId":rows[i]["id"], "claimId":i.to_string()});
        let ack = b.ok("BoardClaim", req.clone()).await;
        assert_eq!(
            ack["prompt"]
                .as_str()
                .unwrap()
                .contains("preserve v2 endpoints"),
            i == 1
        );
        req["epoch"] = ack["epoch"].clone();
        b.complete(&req, "PASS checked").await;
    }
    let thread = b
        .ok(
            "BoardStatus",
            json!({"view":"thread","taskId":rows[3]["id"]}),
        )
        .await;
    assert!(thread["tasks"][0]["actor"]
        .as_str()
        .unwrap()
        .starts_with("contractor/"));
    assert!(thread["tasks"][0]["elapsedMs"].is_u64());
}

#[test]
fn read_only_kind_policy_is_independent_of_actor_conflicts() {
    for kind in ["investigation", "research", "review", "verification"] {
        assert!(crate::is_read_only_kind(kind), "{kind} must be read-only");
    }
    for kind in ["implementation", "unknown-kind"] {
        assert!(
            !crate::is_read_only_kind(kind),
            "{kind} must not be read-only"
        );
    }
    assert!(crate::actors_conflict("alice", "alice"));
    assert!(!crate::actors_conflict("alice", "bob"));
}

#[tokio::test]
async fn independent_implementation_and_read_only_tasks_claim_concurrently() {
    let b = Board::new().await;
    let rows = b
        .create(json!([
            {"key":"write-a","text":"write a"},
            {"key":"write-b","text":"write b"},
            {"key":"inspect","text":"inspect","labels":{"kind":"investigation"}},
            {"key":"review","text":"review","labels":{"kind":"review"}}
        ]))
        .await;
    let mut claims = Vec::new();
    for (index, row) in rows.as_array().unwrap().iter().enumerate() {
        let lease = b
            .ok(
                "BoardClaim",
                json!({"taskId":row["id"],"claimId":format!("parallel-{index}")}),
            )
            .await;
        assert_eq!(lease["epoch"], 1);
        claims.push(lease);
    }
    let actors: std::collections::HashSet<_> = claims
        .iter()
        .map(|lease| lease["actor"].as_str().unwrap())
        .collect();
    assert_eq!(actors.len(), 4);
    let poll = b.poll().await;
    assert_eq!(poll["leases"].as_array().unwrap().len(), 4);
    assert_eq!(poll["tasks"], json!([]));
}

#[tokio::test]
async fn explicit_resource_mutex_and_failed_retry_stay_fenced() {
    let b = Board::new().await;
    let rows = b
        .create(json!([
            {"key":"a","text":"measure","labels":{"resource":"gpu"}},
            {"key":"b","text":"measure again","labels":{"resource":"gpu"}},
            {"key":"c","text":"edit elsewhere"}
        ]))
        .await;
    let first = b
        .ok(
            "BoardClaim",
            json!({"taskId":rows[0]["id"],"claimId":"gpu"}),
        )
        .await;
    let second = b
        .ok(
            "BoardClaim",
            json!({"taskId":rows[2]["id"],"claimId":"other"}),
        )
        .await;
    assert_ne!(first["actor"], second["actor"]);
    assert!(b
        .request(
            "BoardClaim",
            json!({"taskId":rows[1]["id"],"claimId":"same-resource"})
        )
        .await
        .is_err());
    let poll = b.poll().await;
    assert_eq!(poll["leases"].as_array().unwrap().len(), 2);
    assert_eq!(poll["tasks"], json!([]));
    let first_ticket = json!({"taskId":rows[0]["id"],"claimId":"gpu","epoch":first["epoch"]});
    let mut failed = outcome(&first_ticket, "retryable");
    failed["status"] = json!("failed");
    assert_eq!(b.ok("BoardResult", failed).await["state"], "failed");
    let poll = b.poll().await;
    assert_eq!(poll["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(poll["tasks"][0]["id"], rows[1]["id"]);
    b.ok(
        "BoardControl",
        json!({"action":"reopen","taskId":rows[0]["id"]}),
    )
    .await;
    let retry = json!({"taskId":rows[0]["id"],"claimId":"attempt2"});
    assert_eq!(b.ok("BoardClaim", retry).await["epoch"], 2);
    assert!(b
        .request("BoardResult", outcome(&first_ticket, "stale"))
        .await
        .is_err());
}

#[tokio::test]
#[ignore = "waits for the shortest real rs-board lease (30 seconds)"]
async fn expired_run_never_overwrites_a_replacement() {
    use std::time::Duration;
    let b = Board::new().await;
    let tasks = b
        .create(json!([{"key":"write","text":"change index"}]))
        .await;
    let ticket = b.claim(&tasks[0]).await;
    assert!(b
        .request(
            "BoardControl",
            json!({"action":"unblock","taskId":ticket["taskId"]})
        )
        .await
        .is_err());
    b.ok("BoardRenew", ticket.clone()).await;
    let mut journal = b.app.files.read().await.unwrap();
    let receipt = journal.claims.values_mut().next().unwrap();
    let _held = b
        .app
        .client(&receipt.actor)
        .resume_claim(receipt.proof.take().unwrap(), Duration::from_secs(30))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(30)).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while b.poll().await["leases"] != json!([]) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(b.poll().await["tasks"], json!([]));
    let summary = b.ok("BoardStatus", json!({})).await;
    assert_eq!(summary["counts"]["blocked"], 1);
    b.ok(
        "BoardControl",
        json!({"action":"unblock","taskId":ticket["taskId"]}),
    )
    .await;
    let second = json!({"taskId":ticket["taskId"],"claimId":"reconciled","epoch":2});
    assert_eq!(b.ok("BoardClaim", second.clone()).await["epoch"], 2);
    assert!(b
        .request("BoardResult", outcome(&ticket, "stale"))
        .await
        .is_err());
    assert!(b.request("BoardRenew", ticket.clone()).await.is_err());
    b.complete(&second, "fresh evidence").await;
    let thread = b
        .ok(
            "BoardStatus",
            json!({"view":"thread","taskId":ticket["taskId"]}),
        )
        .await;
    assert_eq!(thread["messages"].as_array().unwrap().len(), 1);
    assert_eq!(thread["messages"][0]["text"], "fresh evidence");
}

#[tokio::test]
async fn cancel_plan_keeps_verified_artifacts_and_reports_stranded_branches() {
    let b = Board::new().await;
    let rows = b
        .create(json!([
            {"key":"done","text":"prepare"},
            {"key":"running","text":"migrate"},
            {"key":"tail","text":"integrate","needs":[{"key":"running"}]}
        ]))
        .await;
    b.complete(&b.claim(&rows[0]).await, "preserved evidence")
        .await;
    let active = b.claim(&rows[1]).await;
    let other = b
        .ok(
            "BoardPlan",
            json!({"requestId":"r2","tasks":[
                {"key":"dependent","text":"summarize","needs":[rows[2]["id"]]},
                {"key":"unrelated","text":"unrelated"}
            ]}),
        )
        .await;
    let stop = json!({"action":"cancelPlan","taskId":rows[1]["id"],"reason":"target changed"});
    let ack = b.ok("BoardControl", stop.clone()).await;
    assert_eq!(ack["completed"], 1);
    assert_eq!(ack["canceled"], 2);
    assert_eq!(b.ok("BoardControl", stop).await, ack);
    assert!(b
        .request("BoardResult", outcome(&active, "late result"))
        .await
        .is_err());
    assert!(b.request("BoardRenew", active).await.is_err());
    let page = b.poll().await;
    assert_eq!(page["leases"], json!([]));
    assert_eq!(page["tasks"][0]["id"], other["tasks"][1]["id"]);
    assert_eq!(page["deliveries"][0]["taskId"], other["tasks"][0]["id"]);
    let thread = b
        .ok(
            "BoardStatus",
            json!({"view":"thread","taskId":rows[0]["id"]}),
        )
        .await;
    assert_eq!(thread["messages"][0]["text"], "preserved evidence");
}

#[tokio::test]
async fn interrupted_plan_cancellation_is_completed_on_restart() {
    let b = Board::new().await;
    let tasks = b
        .create(json!([{"key":"first","text":"a"},{"key":"second","text":"b"}]))
        .await;
    let mut journal = b.app.files.read().await.unwrap();
    journal.plans.values_mut().next().unwrap().dispatch =
        super::journal::Dispatch::Canceling("stop".into());
    b.app.files.write(&journal).await.unwrap();
    b.app
        .client("coordinator")
        .cancel_task(tasks[0]["id"].as_str().unwrap(), "stop")
        .await
        .unwrap();
    let b = b.reopen().await;
    assert!(b
        .request(
            "BoardClaim",
            json!({"taskId":tasks[1]["id"],"claimId":"denied"})
        )
        .await
        .is_err());
    let poll = b.poll().await;
    assert_eq!(poll["active"], false);
    assert_eq!(
        b.ok("BoardStatus", json!({})).await["counts"]["canceled"],
        2
    );
}

#[tokio::test]
async fn sdk_commit_survives_loss_of_the_final_private_ack() {
    let b = Board::new().await;
    let tasks = b.create(json!([{"key":"a","text":"write"}])).await;
    let lease = b.claim(&tasks[0]).await;
    let mut before = b.app.files.read().await.unwrap();
    let expected = b.complete(&lease, "evidence").await;
    let after = b.app.files.read().await.unwrap();
    // Simulate a crash after SDK settlement and before the final journal write.
    before.claims.values_mut().next().unwrap().settlement =
        after.claims.values().next().unwrap().settlement.clone();
    b.app.files.write(&before).await.unwrap();
    let b = b.reopen().await;
    assert_eq!(b.complete(&lease, "evidence").await, expected);
    let thread = b
        .ok(
            "BoardStatus",
            json!({"view":"thread","taskId":lease["taskId"]}),
        )
        .await;
    assert_eq!(thread["messages"].as_array().unwrap().len(), 1);
    let durable = b.app.files.read().await.unwrap();
    let settled = durable.claims.values().next().unwrap();
    assert!(settled.committed && settled.token.is_empty() && settled.proof.is_none());
}

#[tokio::test]
async fn issue_delivery_gets_new_id_after_unblock_with_same_reason() {
    let mut b = DeliveryBoard::new().await;
    let tasks = b.board.create(json!([{"key":"a","text":"work"}])).await;
    let id = tasks[0]["id"].clone();
    b.board
        .ok(
            "BoardControl",
            json!({"action":"block","taskId":id,"reason":"x"}),
        )
        .await;
    let first = b.poll().await;
    let first_delivery = first["deliveries"][0].clone();
    assert_eq!(first["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(first_delivery["taskId"], id);
    assert_eq!(b.poll().await["deliveries"][0]["id"], first_delivery["id"]);
    b.ack(&first_delivery).await;
    assert_eq!(b.poll().await["deliveries"], json!([]));
    b.board
        .ok("BoardControl", json!({"action":"unblock","taskId":id}))
        .await;
    b.board
        .ok(
            "BoardControl",
            json!({"action":"block","taskId":id,"reason":"x"}),
        )
        .await;
    let second = b.poll().await;
    let second_delivery = second["deliveries"][0].clone();
    assert_eq!(second["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(second_delivery["taskId"], id);
    assert_ne!(second_delivery["id"], first_delivery["id"]);
    assert_eq!(b.poll().await["deliveries"][0]["id"], second_delivery["id"]);
    b.ack(&second_delivery).await;
    assert_eq!(b.poll().await["deliveries"], json!([]));
}

#[tokio::test]
async fn paused_plan_still_delivers_issues_until_acked() {
    let mut b = DeliveryBoard::new().await;
    let tasks = b
        .board
        .create(json!([
            {"key":"a","text":"first","labels":{"kind":"research"}},
            {"key":"b","text":"second","labels":{"kind":"research"}}
        ]))
        .await;
    let first = b.board.claim(&tasks[0]).await;
    let second = b.board.claim(&tasks[1]).await;
    b.board
        .ok(
            "BoardControl",
            json!({"action":"pause","taskId":tasks[0]["id"]}),
        )
        .await;
    b.settle(&first, "blocked", "need input").await;
    b.settle(&second, "failed", "boom").await;
    let paused = b.poll().await;
    assert_eq!(paused["tasks"], json!([]));
    let deliveries = paused["deliveries"].as_array().unwrap().clone();
    assert_eq!(deliveries.len(), 2);
    let mut found: Vec<_> = deliveries
        .iter()
        .map(|d| d["taskId"].as_str().unwrap())
        .collect();
    found.sort_unstable();
    let mut expected = vec![
        tasks[0]["id"].as_str().unwrap(),
        tasks[1]["id"].as_str().unwrap(),
    ];
    expected.sort_unstable();
    assert_eq!(found, expected);
    assert_eq!(b.poll().await["deliveries"], paused["deliveries"]);
    b.board
        .ok(
            "BoardControl",
            json!({"action":"resume","taskId":tasks[0]["id"]}),
        )
        .await;
    assert_eq!(b.poll().await["deliveries"], paused["deliveries"]);
    for delivery in &deliveries {
        b.ack(delivery).await;
    }
    assert_eq!(b.poll().await["deliveries"], json!([]));
    b.board
        .ok(
            "BoardControl",
            json!({"action":"pause","taskId":tasks[0]["id"]}),
        )
        .await;
    b.board
        .ok(
            "BoardControl",
            json!({"action":"resume","taskId":tasks[0]["id"]}),
        )
        .await;
    assert_eq!(b.poll().await["deliveries"], json!([]));
}

#[tokio::test]
async fn paused_plan_still_reports_completed_summary_once() {
    let mut b = DeliveryBoard::new().await;
    let tasks = b.board.create(json!([{"key":"a","text":"deliver"}])).await;
    let ticket = b.board.claim(&tasks[0]).await;
    b.board
        .ok(
            "BoardControl",
            json!({"action":"pause","taskId":tasks[0]["id"]}),
        )
        .await;
    b.board.complete(&ticket, "artifact").await;
    let first = b.poll().await;
    assert_eq!(first["tasks"], json!([]));
    let deliveries = first["deliveries"].as_array().unwrap();
    assert_eq!(deliveries.len(), 1);
    let delivery = deliveries[0].clone();
    assert!(delivery["text"]
        .as_str()
        .unwrap()
        .contains("1 tasks completed"));
    assert_eq!(b.poll().await["deliveries"], first["deliveries"]);
    b.ack(&delivery).await;
    assert_eq!(b.poll().await["deliveries"], json!([]));
    b.board
        .ok(
            "BoardControl",
            json!({"action":"resume","taskId":tasks[0]["id"]}),
        )
        .await;
    assert_eq!(b.poll().await["deliveries"], json!([]));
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
    assert!(b.app.files.read().await.unwrap().plans.is_empty());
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

#[tokio::test]
async fn project_capacity_is_shared_while_sessions_keep_own_task_permissions() {
    let b = Board::new().await;
    let tasks = b.create(json!([{"key":"a","text":"edit"}])).await;
    let reader = scope(
        "second",
        json!({"requestId":"r1","tasks":[{"key":"a","text":"inspect","labels":{"kind":"research"}}]}),
    );
    let another = b
        .app
        .call("BoardPlan", &reader, "coordinator")
        .await
        .unwrap();
    let claim = scope(
        "second",
        json!({"taskId":another["tasks"][0]["id"],"claimId":"second-claim"}),
    );
    let writer = b.claim(&tasks[0]).await;
    b.app
        .call("BoardClaim", &claim, "coordinator")
        .await
        .unwrap();
    let second_poll = b
        .app
        .call("BoardPoll", &scope("second", json!({})), "coordinator")
        .await
        .unwrap();
    assert_eq!(second_poll["leases"].as_array().unwrap().len(), 1);
    let cancel = scope(
        "second",
        json!({"action":"cancelPlan","taskId":tasks[0]["id"],"reason":"foreign task"}),
    );
    assert!(b
        .app
        .call("BoardControl", &cancel, "coordinator")
        .await
        .is_err());
    b.complete(&writer, "saved").await;
}

#[tokio::test]
async fn scoped_employee_can_publish_read_only_follow_ups_once() {
    let board = Board::new().await;
    let tasks = board
        .create(json!([
            {"key":"inspect", "text":"Decide what to research.", "for":"alice",
                "labels":{"delegate":"research"}}
        ]))
        .await;
    let mut completed = board.claim(&tasks[0]).await;
    completed["runId"] = json!("check");
    completed["status"] = json!("completed");
    completed["result"] = json!("Two follow-up checks.");
    completed["followUps"] = json!([
        {"target":"self","text":"Compare the public docs."},
        {"target":"contractor","text":"Check the version."}
    ]);
    board.ok("BoardResult", completed.clone()).await;
    let board = board.reopen().await;
    board.ok("BoardResult", completed.clone()).await;
    let page = board.poll().await;
    assert_eq!(page["deliveries"], json!([]));
    let rows = page["tasks"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["actor"], "alice");
    assert_eq!(rows[1]["employment"], "contractor");
    for row in rows {
        assert_eq!(row["kind"], "research");
        let mut attempt = board.claim(row).await;
        attempt["status"] = json!("completed");
        attempt["runId"] = json!("denied");
        attempt["result"] = json!("proposal");
        attempt["followUps"] = completed["followUps"].clone();
        assert!(board.request("BoardResult", attempt.clone()).await.is_err());
        attempt.as_object_mut().unwrap().remove("followUps");
        board.ok("BoardResult", attempt).await;
    }
    assert_eq!(
        board.poll().await["deliveries"].as_array().unwrap().len(),
        1
    );
}
