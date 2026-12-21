use super::*;

fn message(id: &str) -> Value {
    json!({
        "id":id, "by":{"actor":"alice", "principal":"private"}, "text":"hello",
        "createdAt":"2026-10-01T00:00:00Z", "proof":"private"
    })
}

#[test]
fn human_operations_reject_credential_and_identity_spoofing() {
    for extra in [
        "actor", "_meta", "profile", "_session", "user", "epoch", "token", "view", "proof", "name",
        "channel", "args", "action", "assignee",
    ] {
        let mut input = json!({"taskId":"9","requestId":"good","text":"hello"});
        input[extra] = json!("admin");
        assert!(command("board/reply", &input).is_err());
    }
    for method in [
        "board/task_claim",
        "board/task_renew",
        "board/wait",
        "board/task_update",
    ] {
        assert!(command(method, &json!({})).is_err());
    }
    for invalid in [
        json!({"limit":0}),
        json!({"limit":100}),
        json!({"state":"bogus"}),
        json!({"state":"latest","cursor":"4"}),
    ] {
        assert!(command("board/tasks", &invalid).is_err());
    }
    assert!(command("board/thread", &json!({})).is_err());
    let (name, args) = command("board/reopen", &json!({"sessionId":"s","taskId":"7"})).unwrap();
    assert_eq!(name, "task_update");
    assert_eq!(args, json!({"id":"7","action":"reopen"}));
    assert!(project(
        name,
        &args,
        r#"{"task":{"id":"8","task":{"state":"ready"}}}"#
    )
    .is_err());
    assert_eq!(
        project(
            name,
            &args,
            r#"{"task":{"id":"7","task":{"state":"ready"}}}"#
        )
        .unwrap(),
        json!({"accepted":true})
    );
}

#[test]
fn native_page_keeps_public_fields_and_pages_after_the_last_displayed_id() {
    let (name, args) = command(
        "board/tasks",
        &json!({"state":"all","limit":1,"cursor":"2"}),
    )
    .unwrap();
    assert_eq!(name, "tasks");
    assert_eq!(
        args,
        json!({"channel":"work","state":"all","limit":2,"after":"2"})
    );
    let mut root = message("9");
    root["task"] = json!({"state":"claimed","claim":{"actor":"builder","token":"private"},"for":"assigned","needs":["8"]});
    let mut next = message("11");
    next["task"] = json!({"state":"blocked","blocked":{"reason":"waiting on approval"},"needs":[]});
    let wire = json!({"tasks":[{"message":root,"replies":4},{"message":next,"replies":0}],"cursor":"59","credentials":"private"});
    let page = project(name, &args, &wire.to_string()).unwrap();
    assert_eq!(page["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(page["tasks"][0]["id"], "9");
    assert_eq!(page["tasks"][0]["actor"], "builder");
    assert_eq!(page["tasks"][0]["needs"], json!(["8"]));
    assert_eq!(page["tasks"][0]["replies"], 4);
    assert_eq!(page["cursor"], "9");
    assert!(!page.to_string().contains("private"));

    let (_, first_page) = command("board/tasks", &json!({"limit":2})).unwrap();
    assert_eq!(
        first_page,
        json!({"state":"open","channel":"work","limit":3})
    );
    let page = project(name, &first_page, &wire.to_string()).unwrap();
    assert!(page["cursor"].is_null());
    assert_eq!(page["tasks"][1]["reason"], "waiting on approval");
    assert!(project(name, &args, "{}").is_err());
    assert!(project(
        name,
        &args,
        &json!({"tasks":[{"message":message("9"),"replies":4}]}).to_string()
    )
    .is_err());
}

#[test]
fn thread_replays_only_the_first_root_and_uses_reply_ids_not_event_cursor() {
    let (name, args) = command("board/thread", &json!({"taskId":"2","limit":1})).unwrap();
    assert_eq!(
        (name, &args),
        ("read", &json!({"id":"2","after":"2","limit":2}))
    );
    let wire = json!({"message":message("2"),"replies":[message("4"),message("7")],"cursor":"35"});
    let page = project(name, &args, &wire.to_string()).unwrap();
    assert_eq!(page["messages"].as_array().unwrap().len(), 2);
    assert_eq!(page["messages"][0]["id"], "2");
    assert_eq!(page["cursor"], "4");
    assert!(!page.to_string().contains("private"));
    let (_, next) = command(
        "board/thread",
        &json!({"taskId":"2","limit":1,"cursor":"4"}),
    )
    .unwrap();
    assert_eq!(next["after"], "4");
    let last = project(
        name,
        &next,
        &json!({"message":message("2"),"replies":[message("7")],"cursor":"35"}).to_string(),
    )
    .unwrap();
    assert_eq!(last["messages"].as_array().unwrap().len(), 1);
    assert_eq!(last["messages"][0]["id"], "7");
    assert!(last["cursor"].is_null());
    assert!(project(
        name,
        &next,
        &json!({"message":message("3"),"replies":[]}).to_string()
    )
    .is_err());
}

#[test]
fn inbox_uses_older_cursor_and_links_latest_message_to_thread() {
    let (name, args) = command("board/inbox", &json!({"cursor":"101","limit":5})).unwrap();
    assert_eq!(args, json!({"before":"101","limit":5}));
    let wire = json!({"items":[{"thread":"19","last":message("24")}],"older":"75","cursor":"500","unread":3});
    let page = project(name, &args, &wire.to_string()).unwrap();
    assert_eq!(page["messages"][0]["threadId"], "19");
    assert_eq!(page["messages"][0]["actor"], "alice");
    assert_eq!(page["cursor"], "75");
    assert_eq!(page["unread"], 3);
    assert!(!page.to_string().contains("private"));
}

#[test]
fn replies_use_native_deduplication_key_and_text_bound() {
    let (name, args) = command(
        "board/reply",
        &json!({"sessionId":"s","taskId":"7","requestId":"key","text":"🌐".repeat(5000)}),
    )
    .unwrap();
    assert_eq!(name, "reply");
    assert_eq!(args["id"], "key");
    assert_eq!(args["re"], "7");
    assert!(project(name, &args, r#"{"message":{"id":"10","re":"8"}}"#).is_err());
    assert!(project(name, &args, r#"{"message":{"id":"10","re":"7"}}"#).is_ok());
    for text in ["", " \n\t", "bad\0text", &"🌐".repeat(5001)] {
        assert!(command(
            "board/reply",
            &json!({"taskId":"7","requestId":"r","text":text})
        )
        .is_err());
    }
}

#[test]
fn oversized_read_preserves_the_cursor_and_never_replays_a_write() {
    let too_large = r#"{"code":"page_too_large"}"#;
    let mut wire = json!({"after":"42","limit":3});
    for name in ["task_update", "reply", "history"] {
        assert!(!shrink_page(name, &mut wire, too_large));
    }
    assert!(!shrink_page("read", &mut wire, "timeout"));
    assert!(shrink_page("read", &mut wire, too_large));
    assert_eq!(wire, json!({"after":"42","limit":2}));
    assert!(!shrink_page("read", &mut wire, too_large));
    assert!(shrink_page("activity", &mut wire, too_large));
    assert_eq!(wire["limit"], 1);
    assert!(!shrink_page("activity", &mut wire, too_large));
}

#[test]
fn task_overview_is_global_and_distinguishes_worker_and_owner_roles() {
    let mut item = message("7");
    item["labels"] = json!({"kind":"review","other":"private"});
    item["channel"] = json!("work");
    item["task"] = json!({
        "state":"claimed","by":"creator","owner":"owner","claim":{"actor":"worker","proof":"private"},
        "for":"assigned","needs":["4"],"epoch":4,"revisionReason":"Fix missing test",
        "proof":"private","result":"public output"
    });
    let attention = json!({"message":item,"replies":51});
    let counts = json!({"total":40,"waiting":0,"ready":0,"claimed":1,"blocked":0,"completed":38,"failed":1,"canceled":0});
    let (name, args) = command("board/tasks", &json!({"state":"failed","limit":1})).unwrap();
    let page = project(
        name,
        &args,
        &json!({"tasks":[],"counts":counts,"attention":[attention]}).to_string(),
    )
    .unwrap();
    assert_eq!(page["tasks"], json!([]));
    assert_eq!(page["overview"]["counts"]["completed"], 38);
    let task = &page["overview"]["attention"][0];
    assert_eq!(task["creator"], "creator");
    assert_eq!(task["owner"], "owner");
    assert_eq!(task["assignee"], "assigned");
    assert_eq!(task["claimant"], "worker");
    assert_eq!(task["kind"], "review");
    assert_eq!(task["revisionReason"], "Fix missing test");
    assert_eq!(task["epoch"], 4);
    assert_eq!(task["replies"], 51);
    assert!(!page.to_string().contains("private"));

    let legacy = project(name, &args, r#"{"tasks":[]}"#).unwrap();
    assert!(legacy["overview"].is_null());
    assert!(project(
        name,
        &args,
        &json!({"tasks":[],"counts":counts}).to_string()
    )
    .is_err());
    let (name, args) = command("board/thread", &json!({"taskId":"7","cursor":"8"})).unwrap();
    let thread = project(
        name,
        &args,
        &json!({"message":item,"replies":[message("9")]}).to_string(),
    )
    .unwrap();
    assert_eq!(thread["task"]["result"], "public output");
    assert_eq!(thread["task"]["id"], "7");
    assert_eq!(thread["messages"][0]["id"], "9");
    assert!(!thread.to_string().contains("private"));
}

#[test]
fn activity_preserves_historical_evidence_without_private_mcp_fields() {
    let (name, args) = command(
        "board/activity",
        &json!({"taskId":"42","limit":2,"cursor":"80"}),
    )
    .unwrap();
    assert_eq!(name, "activity");
    assert_eq!(
        args,
        json!({"channel":"work","id":"42","limit":2,"before":"80"})
    );
    let wire = json!({
        "events":[
            {"cursor":"79","type":"message.posted","at":"2026-12-21T00:00:00Z","by":{"actor":"alice","principal":"private"},
             "payload":{"id":"79","thread":"42","token":"private"},"message":{"text":"Review this","origin":"private"}},
            {"cursor":"61","type":"task.completed","at":"2026-12-20T00:00:00Z","by":null,
             "payload":{"id":"42","thread":"42","epoch":2,"result":"previous result","proof":"private"},
             "message":{"text":"original task","task":{"epoch":3,"claim":{"proof":"private"}}}}
        ],"older":"61"
    });
    let page = project(name, &args, &wire.to_string()).unwrap();
    assert_eq!(page["cursor"], "61");
    assert_eq!(page["events"][0]["id"], "79");
    assert_eq!(page["events"][0]["taskId"], "42");
    assert_eq!(page["events"][0]["actor"], "alice");
    assert_eq!(page["events"][1]["text"], "previous result");
    assert_eq!(page["events"][1]["epoch"], 2);
    assert!(!page.to_string().contains("private"));
    assert!(project(name, &json!({"id":"12"}), &wire.to_string()).is_err());
    assert_eq!(public_error("board_upgrade_required").code, -32006);
}

#[test]
fn board_history_accepts_only_current_visible_work_task_and_never_a_child_thread_id() {
    for method in ["board/activity", "board/history"] {
        assert!(handles(method));
        for field in [
            "threadId",
            "workerId",
            "workerSessionId",
            "child",
            "channel",
            "epoch",
            "proof",
            "action",
        ] {
            let mut p = json!({"taskId":"9","sessionId":"coordinator"});
            p[field] = json!("forged");
            assert!(command(method, &p).is_err(), "{field}");
        }
        assert!(command(method, &json!({"taskId":"../9"})).is_err());
        assert!(command(method, &json!({"taskId":"9","limit":100})).is_err());
    }
    assert!(command("board/history", &json!({})).is_err());
    let (name, args) = command(
        "board/history",
        &json!({"taskId":"9","cursor":"4","limit":8}),
    )
    .unwrap();
    assert_eq!(name, "history");
    assert_eq!(args, json!({"id":"9","cursor":"4","limit":8}));
    let root = json!({"id":"9","channel":"work","task":{"state":"completed"},"createdAt":"2026-12-21T00:00:00Z"});
    let read = |m: Value| history_target(&args, &json!({"message":m}).to_string());
    assert_eq!(
        read(root.clone()).unwrap(),
        ("9".into(), "2026-12-21T00:00:00Z".into())
    );
    for (key, value) in [
        ("id", json!("10")),
        ("channel", json!("elsewhere")),
        ("task", Value::Null),
        ("deleted", json!(true)),
        ("createdAt", json!("")),
    ] {
        let mut bad = root.clone();
        bad[key] = value;
        assert!(read(bad).is_err(), "{key}");
    }
}
