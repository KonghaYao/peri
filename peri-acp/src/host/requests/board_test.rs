use super::*;

#[test]
fn human_operations_reject_credential_and_identity_spoofing() {
    for extra in [
        "actor", "_meta", "profile", "_session", "user", "epoch", "token", "view",
    ] {
        let mut input = json!({"taskId":"9","requestId":"good","text":"hello"});
        input[extra] = json!("admin");
        assert!(command("board/reply", &input).is_err());
    }
    assert!(command("board/tasks", &json!({"limit":99999999})).is_err());
    assert!(command("board/thread", &json!({})).is_err());
    let (name, args) = command("board/reopen", &json!({"sessionId":"s","taskId":"7"})).unwrap();
    assert_eq!(name, "BoardControl");
    assert_eq!(args, json!({"taskId":"7","action":"reopen"}));
}

#[test]
fn ui_projection_discards_non_public_fields_and_rejects_missing_data() {
    let wire = json!({"tasks":[{"id":"9","text":"write","state":"claimed","token":"no"}],"cursor":"44","credentials":"no"});
    let page = project("board/tasks", &wire.to_string()).unwrap();
    assert_eq!(page["tasks"][0]["id"], "9");
    assert_eq!(page["cursor"], "44");
    assert!(!page.to_string().contains("no"));
    assert!(project("board/tasks", "{}").is_err());
    assert!(project("board/summary", r#"{"counts":{}}"#).is_err());
}
