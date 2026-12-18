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

#[test]
fn human_reply_text_has_no_fixed_length_cap() {
    let text = format!("reply\n{}", "界".repeat(10_000));
    assert!(text.len() > 16_384);
    assert!(text.encode_utf16().count() > 10_000);
    let (name, args) = command(
        "board/reply",
        &json!({"sessionId":"s","taskId":"7","requestId":"r","text":text}),
    )
    .unwrap();
    assert_eq!(name, "BoardMessage");
    assert_eq!(args["taskId"], "7");
    assert_eq!(args["requestId"], "r");
    assert_eq!(args["text"], text);
    let (_, args) = command(
        "board/reply",
        &json!({"taskId":"1".repeat(128),"requestId":"r".repeat(128),"text":"ok"}),
    )
    .unwrap();
    assert_eq!(args["taskId"], "1".repeat(128));
    assert_eq!(args["requestId"], "r".repeat(128));
    for text in ["", " \n\t", "bad\0text"] {
        assert!(
            command(
                "board/reply",
                &json!({"taskId":"7","requestId":"r","text":text}),
            )
            .is_err(),
            "{text:?} must be rejected"
        );
    }
    assert!(command("board/reply", &json!({"taskId":"7","requestId":"r"})).is_err());
    assert!(command(
        "board/reply",
        &json!({"taskId":"1".repeat(129),"requestId":"r","text":"ok"}),
    )
    .is_err());
    assert!(command(
        "board/reply",
        &json!({"taskId":"7","requestId":"r".repeat(129),"text":"ok"}),
    )
    .is_err());
}
