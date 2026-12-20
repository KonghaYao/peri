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
