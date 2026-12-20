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
    assert!(!names.iter().any(|name| name == "BoardConsumerReady"));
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
async fn bound_session_views_share_data_and_any_connected_view_can_plan_and_claim() {
    let tmp = TempDir::new().unwrap();
    let a = server(&tmp, "a");
    let b = server(&tmp, "b");
    let other = server(&tmp, "a");
    let plan = json!({"requestId":"p","tasks":[{"key":"one","text":"first task"}]});
    call(&a, "BoardPlan", plan.clone()).await;
    call(&a, "BoardPlan", plan).await;
    assert_eq!(
        call(&b, "BoardStatus", json!({})).await["counts"]["total"],
        1
    );
    assert_eq!(call(&b, "BoardPoll", json!({})).await["tasks"], json!([]));
    // Another connected view of session "a" polls and claims without a
    // readiness handshake or generation ownership.
    let page = call(&other, "BoardPoll", json!({})).await;
    let task = page["tasks"][0]["id"].clone();
    let grant = call(
        &other,
        "BoardClaim",
        json!({"taskId":task,"claimId":"claim-a"}),
    )
    .await;
    assert_eq!(grant["taskId"], task);
    // A different session has its own data scope and freely plans and claims.
    call(
        &b,
        "BoardPlan",
        json!({"requestId":"pb","tasks":[{"key":"two","text":"second task"}]}),
    )
    .await;
    let page_b = call(&b, "BoardPoll", json!({})).await;
    let task_b = page_b["tasks"][0]["id"].clone();
    assert_ne!(task_b, task);
    let grant_b = call(
        &b,
        "BoardClaim",
        json!({"taskId":task_b,"claimId":"claim-b"}),
    )
    .await;
    assert_eq!(grant_b["taskId"], task_b);
    // Cross-session access is rejected by the session data scope, not by an
    // owner or generation check.
    let error = b
        .invoke(
            "BoardClaim",
            json!({"taskId":task,"claimId":"steal"}),
            Caller::Consumer,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("another session"), "{error}");
    assert!(b
        .invoke("BoardPoll", json!({"_session":"a"}), Caller::Consumer)
        .await
        .is_err());
    // Closing one view does not disturb the project shared by the other views.
    call(&b, "BoardClose", json!({})).await;
    assert!(b
        .invoke("BoardStatus", json!({}), Caller::Coordinator)
        .await
        .is_err());
    assert_eq!(
        call(&a, "BoardStatus", json!({})).await["counts"]["claimed"],
        2
    );
    call(&a, "BoardClose", json!({})).await;
    call(&other, "BoardClose", json!({})).await;
    // Reconnecting after close returns the durable state.
    let reopened = server(&tmp, "a");
    assert_eq!(
        call(&reopened, "BoardStatus", json!({})).await["counts"]["claimed"],
        2
    );
    call(&reopened, "BoardClose", json!({})).await;
}

#[tokio::test]
async fn consumer_ready_protocol_is_removed_and_connected_views_operate() {
    let tmp = TempDir::new().unwrap();
    let s = server(&tmp, "s");
    let error = s
        .invoke(
            "BoardConsumerReady",
            json!({"ready":true}),
            Caller::Consumer,
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("unsupported board operation"),
        "{error}"
    );
    let plan = json!({"requestId":"p","tasks":[{"key":"one","text":"task"}]});
    call(&s, "BoardPlan", plan).await;
    let page = call(&s, "BoardPoll", json!({})).await;
    let task = page["tasks"][0]["id"].clone();
    let grant = call(&s, "BoardClaim", json!({"taskId":task,"claimId":"claim"})).await;
    assert_eq!(grant["taskId"], task);
    // A second connected view of the same session polls, renews and releases
    // the shared claim without a readiness handshake.
    let other = server(&tmp, "s");
    assert_eq!(
        call(&other, "BoardPoll", json!({})).await["tasks"],
        json!([])
    );
    assert_eq!(
        call(&other, "BoardStatus", json!({})).await["counts"]["claimed"],
        1
    );
    call(
        &other,
        "BoardRenew",
        json!({"taskId":task,"claimId":"claim","epoch":grant["epoch"]}),
    )
    .await;
    call(
        &other,
        "BoardRelease",
        json!({"taskId":task,"claimId":"claim","epoch":grant["epoch"]}),
    )
    .await;
    assert_eq!(
        call(&other, "BoardStatus", json!({})).await["counts"]["ready"],
        1
    );
    call(&s, "BoardClose", json!({})).await;
    call(&other, "BoardClose", json!({})).await;
}

#[tokio::test]
async fn factory_recovers_followups_and_acks_without_reopening_the_original_job() {
    let tmp = TempDir::new().unwrap();
    let a = server(&tmp, "a");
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

#[tokio::test]
async fn followup_question_delivery_omits_a_result_that_exceeds_the_reminder_limit() {
    let tmp = TempDir::new().unwrap();
    let a = server(&tmp, "a");
    call(
        &a,
        "BoardMembers",
        json!({"action":"add","profile":"alice"}),
    )
    .await;
    let plan = call(&a, "BoardPlan", json!({"requestId":"test","tasks":[
        {"key":"design","text":"decide whether to keep the old input","for":"alice","labels":{"kind":"research"}}
    ]})).await;
    let task = plan["tasks"][0]["id"].clone();
    let grant = call(&a, "BoardClaim", json!({"taskId":task,"claimId":"slot"})).await;
    let big = format!("Keep v1 because:\n{}", "界".repeat(30_000));
    assert!(big.len() > 64 * 1024);
    call(&a, "BoardResult", json!({
        "taskId":task,"claimId":"slot","epoch":grant["epoch"],"runId":"r","status":"completed","result":big
    })).await;
    let final_page = call(&a, "BoardPoll", json!({})).await;
    for delivery in final_page["deliveries"].as_array().unwrap() {
        call(&a, "BoardDeliveryAck", json!({"id":delivery["id"]})).await;
    }
    a.invoke(
        "BoardMessage",
        json!({"taskId":task,"requestId":"q","text":"@alice 为什么保留旧版输入格式？"}),
        Caller::Human,
    )
    .await
    .unwrap();
    let page = call(&a, "BoardPoll", json!({})).await;
    let deliveries = page["deliveries"].as_array().unwrap();
    assert_eq!(deliveries.len(), 1);
    let text = deliveries[0]["text"].as_str().unwrap();
    assert!(
        text.len() < 1024,
        "delivery text must stay small: {}",
        text.len()
    );
    assert!(!text.contains("界"), "{text}");
    assert!(
        text.contains(&format!(
            "BoardStatus view=result taskId={} epoch={}",
            task.as_str().expect("task id"),
            grant["epoch"]
        )),
        "{text}"
    );
    let thread = call(&a, "BoardStatus", json!({"view":"thread","taskId":task})).await;
    assert_eq!(thread["tasks"][0]["result"], big);
    let evidence = thread["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["labels"]["kind"] == "evidence")
        .expect("evidence reply");
    assert_eq!(evidence["text"], big);
    call(&a, "BoardClose", json!({})).await;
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
async fn historical_answers_occupy_only_their_employee_without_kind_serialization() {
    let tmp = TempDir::new().unwrap();
    let a = server(&tmp, "first");
    let b = server(&tmp, "second");
    call(
        &a,
        "BoardMembers",
        json!({"action":"add","profile":"alice"}),
    )
    .await;
    let plan = call(
        &a,
        "BoardPlan",
        json!({"requestId":"doc","tasks":[
            {"key":"file","text":"Write README.md"},
            {"key":"answer","text":"Review README.md","for":"alice","labels":{"kind":"review"}}
        ]}),
    )
    .await;
    let id = &plan["tasks"][0]["id"];
    let alice_task = &plan["tasks"][1]["id"];
    let grant = call(&a, "BoardClaim", json!({"taskId":id,"claimId":"start"})).await;
    let question = json!({"taskId":id,"requestId":"order","text":"@alice what is the order?"});
    call(&b, "BoardMessage", question).await;
    // A claimed implementation no longer hides historical answers.
    let message = call(&b, "BoardPoll", json!({})).await["deliveries"][0]["id"].clone();
    assert!(message.is_string());
    // The answer reserves alice and blocks her task, not unrelated work.
    assert!(a
        .invoke(
            "BoardClaim",
            json!({"taskId":alice_task,"claimId":"alice-answering"}),
            Caller::Consumer
        )
        .await
        .is_err());
    call(
        &a,
        "BoardRelease",
        json!({"claimId":"start","epoch":grant["epoch"],"taskId":id}),
    )
    .await;
    let page = call(&a, "BoardPoll", json!({})).await;
    assert_eq!(page["deliveries"], json!([]));
    let ready: Vec<_> = page["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].clone())
        .collect();
    assert!(ready.contains(id));
    assert!(!ready.contains(alice_task));
    call(
        &b,
        "BoardDeliveryAck",
        json!({"id":message,"reply":"First draft, then review."}),
    )
    .await;
    let released = call(&a, "BoardPoll", json!({})).await;
    let ready: Vec<_> = released["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].clone())
        .collect();
    assert!(ready.contains(id));
    assert!(ready.contains(alice_task));
}

#[tokio::test]
async fn same_employee_runs_one_task_while_other_actors_run_concurrently() {
    let tmp = TempDir::new().unwrap();
    let s = server(&tmp, "s");
    for profile in ["alice", "bob"] {
        call(
            &s,
            "BoardMembers",
            json!({"action":"add","profile":profile}),
        )
        .await;
    }
    let plan = call(
        &s,
        "BoardPlan",
        json!({"requestId":"staff","tasks":[
            {"key":"a1","text":"edit a","for":"alice"},
            {"key":"a2","text":"edit a again","for":"alice"},
            {"key":"b1","text":"edit b","for":"bob"},
            {"key":"c","text":"inspect","labels":{"kind":"investigation"}}
        ]}),
    )
    .await;
    let ids: Vec<_> = plan["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap().to_owned())
        .collect();
    let first = call(&s, "BoardClaim", json!({"taskId":ids[0],"claimId":"a1"})).await;
    assert_eq!(first["actor"], "alice");
    let bob = call(&s, "BoardClaim", json!({"taskId":ids[2],"claimId":"b1"})).await;
    assert_eq!(bob["actor"], "bob");
    let inspection = call(&s, "BoardClaim", json!({"taskId":ids[3],"claimId":"c"})).await;
    assert!(inspection["actor"]
        .as_str()
        .unwrap()
        .starts_with("contractor/"));
    assert!(s
        .invoke(
            "BoardClaim",
            json!({"taskId":ids[1],"claimId":"a2"}),
            Caller::Consumer
        )
        .await
        .is_err());
    call(
        &s,
        "BoardResult",
        json!({
            "taskId":first["taskId"],"claimId":"a1","epoch":first["epoch"],
            "runId":"r","status":"completed","result":"done"
        }),
    )
    .await;
    let second = call(&s, "BoardClaim", json!({"taskId":ids[1],"claimId":"a2"})).await;
    assert_eq!(second["actor"], "alice");
}

#[tokio::test]
async fn only_the_owning_coordinator_can_read_full_result_pages() {
    let tmp = TempDir::new().unwrap();
    let owner = server(&tmp, "primary");
    let plan = call(
        &owner,
        "BoardPlan",
        json!({
            "requestId":"plan", "tasks":[{"key":"job", "text":"collect evidence"}]
        }),
    )
    .await;
    let id = &plan["tasks"][0]["id"];
    let grant = call(&owner, "BoardClaim", json!({"taskId":id, "claimId":"run"})).await;
    let text = "repeat ".repeat(240);
    call(
        &owner,
        "BoardResult",
        json!({
            "taskId":id, "epoch":grant["epoch"], "claimId":"run",
            "status":"completed", "result":text, "runId":"agent"
        }),
    )
    .await;
    let args = json!({"view":"result", "taskId":id, "epoch":grant["epoch"]});
    for caller in [Caller::Human, Caller::Consumer] {
        assert!(owner
            .invoke("BoardStatus", args.clone(), caller)
            .await
            .is_err());
    }
    let other = server(&tmp, "secondary");
    assert!(other
        .invoke("BoardStatus", args.clone(), Caller::Coordinator)
        .await
        .is_err());
    let thread = call(&owner, "BoardStatus", json!({"view":"thread","taskId":id})).await;
    assert_eq!(thread["tasks"][0]["result"], text.trim());
    assert_eq!(thread["messages"][0]["text"], text.trim());
    assert_eq!(call(&owner, "BoardStatus", args).await["result"], text);
    call(&other, "BoardClose", json!({})).await;
    call(&owner, "BoardClose", json!({})).await;
}

#[tokio::test]
async fn human_reply_keeps_over_16k_text_without_truncation() {
    let tmp = TempDir::new().unwrap();
    let s = server(&tmp, "a");
    let plan = call(
        &s,
        "BoardPlan",
        json!({"requestId":"p","tasks":[{"key":"work","text":"write"}]}),
    )
    .await;
    let task = plan["tasks"][0]["id"].clone();
    let text = format!("reply\n{}", "界".repeat(10_001));
    assert!(text.len() > 16_384);
    assert!(text.encode_utf16().count() > 10_000);
    let message = s
        .invoke(
            "BoardMessage",
            json!({"taskId":task,"requestId":"long","text":text}),
            Caller::Human,
        )
        .await
        .unwrap();
    assert_eq!(message["text"], text);
    let thread = call(&s, "BoardStatus", json!({"view":"thread","taskId":task})).await;
    let posted = thread["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["text"] == text)
        .expect("long reply must be stored intact");
    assert_eq!(posted["actor"], crate::factory::HUMAN);
    let error = s
        .invoke(
            "BoardMessage",
            json!({"taskId":task,"requestId":"nul","text":"bad\0text"}),
            Caller::Human,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("NUL"), "{error}");
    call(&s, "BoardClose", json!({})).await;
}
