use super::*;
use tempfile::TempDir;

fn server(tmp: &TempDir, session: &str) -> BoardMcpServer {
    let root = tmp.path().join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    BoardMcpServer::new(BoardInstanceInput::with_storage(
        root,
        session.to_owned(),
        Some(tmp.path().join("storage")),
    ))
}

async fn call(s: &BoardMcpServer, name: &str, args: Value) -> Value {
    let caller = if capability_tool("board", name).unwrap().model_visible {
        Caller::Coordinator
    } else {
        Caller::Consumer
    };
    s.invoke(name, args, caller)
        .await
        .unwrap_or_else(|err| panic!("{name}: {err}"))
}

#[test]
fn advertised_operations_do_not_grant_execution_authority() {
    let tmp = TempDir::new().unwrap();
    let s = server(&tmp, "s1");
    let names: Vec<_> = schema::tools()
        .into_iter()
        .map(|t| t.name.into_owned())
        .collect();
    let declared = peri_acp_types::builtin_mcp::capability("board").unwrap();
    assert_eq!(
        names,
        declared
            .tools
            .iter()
            .filter(|t| t.advertised)
            .map(|t| t.original_name)
            .collect::<Vec<_>>()
    );
    let mut meta = RequestMetaObject::new();
    assert!(s.authorize("BoardPoll", &meta).is_err());
    meta.0 .0.insert(
        INVOCATION_META_KEY.into(),
        json!({"initiatorSessionId":"s1"}),
    );
    assert!(s.authorize("BoardStatus", &meta).is_ok());
    assert!(server(&tmp, "s2").authorize("BoardStatus", &meta).is_err());
    assert!(s.authorize("BoardClaim", &meta).is_err());
    let token = s.input.consumer_token();
    assert!(!format!("{:?}", s).contains(&token));
    meta.0
         .0
        .insert(BOARD_CONSUMER_META_KEY.into(), json!(token));
    assert!(s.authorize("BoardClaim", &meta).is_err());
    meta.0 .0.remove(INVOCATION_META_KEY);
    assert!(s.authorize("BoardClaim", &meta).is_ok());
    assert!(server(&tmp, "s1").authorize("BoardClaim", &meta).is_err());
    assert!(s.authorize("BoardPlan", &meta).is_err());
}

#[tokio::test]
async fn two_bound_views_share_data_not_consumer_rights() {
    let tmp = TempDir::new().unwrap();
    let a = server(&tmp, "a");
    let b = server(&tmp, "b");
    let other = server(&tmp, "a");
    let plan = json!({"requestId":"p","tasks":[{"key":"one","text":"first task"}]});
    assert!(a
        .invoke("BoardPlan", plan.clone(), Caller::Coordinator)
        .await
        .is_err());
    call(&a, "BoardConsumerReady", json!({"ready":true})).await;
    assert!(other
        .invoke(
            "BoardConsumerReady",
            json!({"ready":true}),
            Caller::Consumer
        )
        .await
        .is_err());
    for op in [
        "BoardPoll",
        "BoardDeliveryAck",
        "BoardRenew",
        "BoardResult",
        "BoardRelease",
    ] {
        let err = other
            .invoke(op, json!({}), Caller::Consumer)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("generation conflict"));
    }
    call(&a, "BoardPlan", plan.clone()).await;
    call(&a, "BoardPlan", plan).await;
    assert_eq!(
        call(&b, "BoardStatus", json!({})).await["counts"]["total"],
        1
    );
    assert_eq!(call(&b, "BoardPoll", json!({})).await["tasks"], json!([]));
    assert!(b
        .invoke("BoardPoll", json!({"_session":"a"}), Caller::Consumer)
        .await
        .is_err());
    call(&b, "BoardClose", json!({})).await;
    assert_eq!(
        call(&a, "BoardPoll", json!({})).await["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    call(&a, "BoardClose", json!({})).await;
    assert!(a
        .invoke("BoardStatus", json!({}), Caller::Coordinator)
        .await
        .is_err());
    call(&other, "BoardConsumerReady", json!({"ready":true})).await;
    assert_eq!(
        call(&other, "BoardPoll", json!({})).await["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    call(&other, "BoardClose", json!({})).await;
}

#[tokio::test]
async fn factory_recovers_followups_and_acks_without_reopening_the_original_job() {
    let tmp = TempDir::new().unwrap();
    let a = server(&tmp, "a");
    call(&a, "BoardConsumerReady", json!({"ready":true})).await;
    call(
        &a,
        "BoardMembers",
        json!({"action":"add","profile":"alice"}),
    )
    .await;
    let plan=call(&a,"BoardPlan",json!({"requestId":"test","tasks":[
        {"key":"design","text":"decide whether to keep the old input","for":"alice","labels":{"kind":"research"}}
    ]})).await;
    let task = plan["tasks"][0]["id"].clone();
    let grant = call(&a, "BoardClaim", json!({"taskId":task,"claimId":"slot"})).await;
    assert_eq!(grant["actor"], "alice");
    let result = json!({"taskId":task,"claimId":"slot","epoch":grant["epoch"],"runId":"r","status":"completed","result":"Keep v1 for older readers."});
    call(&a, "BoardResult", result.clone()).await;
    call(&a, "BoardResult", result).await;
    let final_page = call(&a, "BoardPoll", json!({})).await;
    assert_eq!(final_page["deliveries"].as_array().unwrap().len(), 1);
    call(
        &a,
        "BoardDeliveryAck",
        json!({"id":final_page["deliveries"][0]["id"]}),
    )
    .await;
    let reply = json!({"taskId":task,"requestId":"q","text":"@alice 为什么保留旧版输入格式？"});
    let message = a
        .invoke("BoardMessage", reply.clone(), Caller::Human)
        .await
        .unwrap();
    assert_eq!(
        a.invoke("BoardMessage", reply, Caller::Human)
            .await
            .unwrap()["id"],
        message["id"]
    );
    let before = call(&a, "BoardPoll", json!({})).await;
    assert_eq!(before["deliveries"][0]["actor"], "alice", "{before}");
    call(&a, "BoardClose", json!({})).await;
    let b = server(&tmp, "a");
    let after = call(&b, "BoardPoll", json!({})).await;
    assert_eq!(before, after);
    assert_eq!(after["tasks"], json!([]));
    assert!(after["deliveries"][0]["text"]
        .as_str()
        .unwrap()
        .contains("older readers"));
    let ack = json!({"id":after["deliveries"][0]["id"],"reply":"v1 是旧读取器所需的格式。"});
    call(&b, "BoardDeliveryAck", ack.clone()).await;
    call(&b, "BoardDeliveryAck", ack).await;
    assert_eq!(
        call(&b, "BoardPoll", json!({})).await["deliveries"],
        json!([])
    );
    let thread = call(&b, "BoardStatus", json!({"view":"thread","taskId":task})).await;
    assert_eq!(thread["tasks"][0]["state"], "completed");
    assert_eq!(
        thread["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["text"] == "v1 是旧读取器所需的格式。")
            .count(),
        1
    );
    call(&b, "BoardClose", json!({})).await;
}

// Only the second deliverable is a direct dependency of the review.
async fn pending_review(owner: &BoardMcpServer) -> (Value, Value) {
    call(owner, "BoardConsumerReady", json!({"ready":true})).await;
    let plan = json!({"requestId":"release","tasks":[
        {"key":"build","text":"build package"},
        {"key":"docs","text":"write release notes","needs":[{"key":"build"}]},
        {"key":"check","text":"check release notes","needs":[{"key":"docs"}],"labels":{"kind":"review"}}
    ]});
    let receipt = call(owner, "BoardPlan", plan.clone()).await;
    for (index, key) in ["build", "docs"].into_iter().enumerate() {
        let id = &receipt["tasks"][index]["id"];
        let grant = call(owner, "BoardClaim", json!({"taskId":id,"claimId":key})).await;
        call(
            owner,
            "BoardResult",
            json!({
                "taskId":id,"claimId":key,"epoch":grant["epoch"],"runId":key,
                "status":"completed","result":format!("produced {key}")
            }),
        )
        .await;
    }
    let id = &receipt["tasks"][2]["id"];
    let grant = call(owner, "BoardClaim", json!({"taskId":id,"claimId":"check"})).await;
    let result = json!({
        "taskId":id,"claimId":"check","epoch":grant["epoch"],"runId":"check",
        "status":"completed","result":"PASS checked release notes"
    });
    (plan, result)
}

#[tokio::test]
async fn completion_reports_missing_direct_review_until_owner_acknowledges() {
    let tmp = TempDir::new().unwrap();
    let owner = server(&tmp, "owner");
    let (plan, result) = pending_review(&owner).await;
    assert_eq!(
        call(&owner, "BoardPoll", json!({})).await["deliveries"],
        json!([])
    );
    call(&owner, "BoardResult", result).await;
    let page = call(&owner, "BoardPoll", json!({})).await;
    let deliveries = &page["deliveries"];
    assert_eq!(deliveries.as_array().unwrap().len(), 1);
    let text = deliveries[0]["text"].as_str().unwrap();
    assert!(
        text.contains(
            "3 tasks completed, 1 independent checks, 1 deliverables without a direct review"
        ),
        "{text}"
    );
    assert!(
        text.contains("request missing checks before delivery"),
        "{text}"
    );
    let id = deliveries[0]["id"].as_str().unwrap();
    assert!(!id.is_empty());
    let ack = json!({"id":id});

    // Shared status and even knowledge of the ID cannot consume the owner's delivery.
    let other = server(&tmp, "other");
    assert_eq!(
        call(&other, "BoardStatus", json!({})).await["counts"]["completed"],
        3
    );
    assert_eq!(
        call(&other, "BoardPoll", json!({})).await["deliveries"],
        json!([])
    );
    call(&other, "BoardDeliveryAck", ack.clone()).await;
    call(&other, "BoardClose", json!({})).await;
    call(&owner, "BoardClose", json!({})).await;

    let resumed = server(&tmp, "owner");
    assert_eq!(
        &call(&resumed, "BoardPoll", json!({})).await["deliveries"],
        deliveries
    );
    call(&resumed, "BoardDeliveryAck", ack.clone()).await;
    call(&resumed, "BoardDeliveryAck", ack).await;
    call(&resumed, "BoardClose", json!({})).await;

    let reopened = server(&tmp, "owner");
    call(&reopened, "BoardConsumerReady", json!({"ready":true})).await;
    call(&reopened, "BoardPlan", plan).await;
    let page = call(&reopened, "BoardPoll", json!({})).await;
    assert_eq!(page["deliveries"], json!([]));
    assert_eq!(page["tasks"], json!([]));
    call(&reopened, "BoardClose", json!({})).await;
}

#[tokio::test]
async fn canceled_plan_rejects_late_review_after_restart_and_replay() {
    let tmp = TempDir::new().unwrap();
    let owner = server(&tmp, "owner");
    let (plan, result) = pending_review(&owner).await;
    let id = &result["taskId"];
    call(
        &owner,
        "BoardControl",
        json!({
            "action":"cancelPlan","taskId":id,"reason":"release withdrawn"
        }),
    )
    .await;
    call(&owner, "BoardClose", json!({})).await;
    let resumed = server(&tmp, "owner");
    call(&resumed, "BoardConsumerReady", json!({"ready":true})).await;
    let replay = call(&resumed, "BoardPlan", plan).await;
    assert_eq!(replay["tasks"][2]["id"], *id);
    let err = resumed
        .invoke("BoardResult", result.clone(), Caller::Consumer)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("claim_lost"), "{err}");
    let thread = call(
        &resumed,
        "BoardStatus",
        json!({"view":"thread","taskId":id}),
    )
    .await;
    assert_eq!(thread["tasks"][0]["state"], "canceled");
    assert_eq!(thread["messages"], json!([]));
    let page = call(&resumed, "BoardPoll", json!({})).await;
    assert_eq!(page["active"], false);
    assert_eq!(page["deliveries"], json!([]));
    call(&resumed, "BoardClose", json!({})).await;
}

#[tokio::test]
async fn reject_project_with_private_board_storage_in_scope() {
    let tmp = TempDir::new().unwrap();
    let instance = BoardInstanceInput::with_storage(
        tmp.path().to_owned(),
        "test".to_owned(),
        Some(tmp.path().join("storage")),
    );
    assert!(instance.project().await.is_err());
}

#[tokio::test]
async fn interactive_views_decode_and_member_removal_respects_open_assignments() {
    use peri_acp_types::board::{Members, Messages, Summary, Tasks};

    let tmp = TempDir::new().unwrap();
    let s = server(&tmp, "a");
    call(&s, "BoardConsumerReady", json!({"ready":true})).await;
    call(
        &s,
        "BoardMembers",
        json!({"action":"add", "profile":"alice"}),
    )
    .await;
    let result = call(
        &s,
        "BoardPlan",
        json!({"requestId":"one", "tasks":[
            {"key":"first", "text":"write a test", "for":"alice"}
        ]}),
    )
    .await;
    let id = &result["tasks"][0]["id"];
    let remove = json!({"action":"remove","profile":"alice"});
    assert!(s
        .invoke("BoardMembers", remove.clone(), Caller::Coordinator)
        .await
        .is_err());
    s.invoke(
        "BoardMessage",
        json!({"requestId":"q", "taskId":id, "text":"@coordinator please confirm"}),
        Caller::Human,
    )
    .await
    .unwrap();
    let summary = call(&s, "BoardStatus", json!({})).await;
    assert_eq!(
        serde_json::from_value::<Summary>(summary)
            .unwrap()
            .counts
            .ready,
        1
    );
    let tasks = call(&s, "BoardStatus", json!({"view":"tasks"})).await;
    assert_eq!(
        serde_json::from_value::<Tasks>(tasks).unwrap().tasks.len(),
        1
    );
    let members = call(&s, "BoardStatus", json!({"view":"members"})).await;
    assert_eq!(
        serde_json::from_value::<Members>(members)
            .unwrap()
            .members
            .len(),
        2
    );
    for view in ["thread", "inbox"] {
        let page = call(&s, "BoardStatus", json!({"taskId":id,"view":view})).await;
        let decoded: Messages = serde_json::from_value(page.clone()).unwrap();
        assert!(
            decoded
                .messages
                .iter()
                .any(|m| m.actor == "human" && m.task_id.as_ref().is_some_and(|v| v == id)),
            "{page}"
        );
    }
    call(
        &s,
        "BoardControl",
        json!({"taskId":id, "action":"assign", "for":null}),
    )
    .await;
    call(&s, "BoardMembers", remove).await;
    call(&s, "BoardClose", json!({})).await;
}

#[tokio::test]
async fn historical_answers_share_the_project_employee_and_reader_budget() {
    let tmp = TempDir::new().unwrap();
    let a = server(&tmp, "first");
    let b = server(&tmp, "second");
    for current in [&a, &b] {
        call(current, "BoardConsumerReady", json!({"ready":true})).await;
    }
    call(
        &a,
        "BoardMembers",
        json!({"action":"add","profile":"alice"}),
    )
    .await;
    let plan = call(
        &a,
        "BoardPlan",
        json!({"requestId":"doc","tasks":[{"key":"file","text":"Write README.md"}]}),
    )
    .await;
    let id = &plan["tasks"][0]["id"];
    let grant = call(&a, "BoardClaim", json!({"taskId":id,"claimId":"start"})).await;
    let question = json!({"taskId":id,"requestId":"order","text":"@alice what is the order?"});
    call(&b, "BoardMessage", question.clone()).await;
    assert_eq!(
        call(&b, "BoardPoll", json!({})).await["deliveries"],
        json!([])
    );
    call(
        &a,
        "BoardRelease",
        json!({"claimId":"start","epoch":grant["epoch"],"taskId":id}),
    )
    .await;
    let message = call(&b, "BoardPoll", json!({})).await["deliveries"][0]["id"].clone();
    assert!(message.is_string());
    call(&a, "BoardMessage", question).await;
    let page = call(&a, "BoardPoll", json!({})).await;
    assert_eq!(page["deliveries"], json!([]));
    assert_eq!(page["tasks"], json!([]));
    assert!(a
        .invoke(
            "BoardClaim",
            json!({"taskId":id,"claimId":"stale"}),
            Caller::Consumer
        )
        .await
        .is_err());
    call(
        &b,
        "BoardDeliveryAck",
        json!({"id":message,"reply":"First draft, then review."}),
    )
    .await;
    let next = call(&a, "BoardPoll", json!({})).await;
    assert_eq!(next["deliveries"][0]["actor"], "alice");
    call(
        &a,
        "BoardDeliveryAck",
        json!({"id":next["deliveries"][0]["id"],"reply":"Draft first."}),
    )
    .await;
    assert_eq!(
        call(&a, "BoardPoll", json!({})).await["tasks"][0]["id"],
        *id
    );
}
