use super::*;

#[test]
fn restricts_native_read_and_reply_to_the_held_task() {
    assert_eq!(
        Operation::Read
            .bind("17", 1, json!({"after":"42","limit":2}))
            .unwrap(),
        json!({"id":"17","after":"42","limit":2})
    );
    let args = json!({"id":"progress","text":"updated"});
    let reply = Operation::Reply.bind("17", 1, args.clone()).unwrap();
    assert_eq!(
        reply,
        json!({"re":"17","id":"peri:reply:17:1:progress","text":"updated"})
    );
    assert_eq!(Operation::Reply.bind("17", 1, args.clone()).unwrap(), reply);
    assert_ne!(
        Operation::Reply.bind("17", 2, args.clone()).unwrap()["id"],
        reply["id"]
    );
    assert_ne!(
        Operation::Reply.bind("18", 1, args).unwrap()["id"],
        reply["id"]
    );
}

#[test]
fn rejects_scope_changes_hidden_metadata_and_invalid_input_before_dispatch() {
    for key in [
        "profile", "proof", "channel", "re", "_meta", "labels", "server",
    ] {
        assert!(Operation::Read.bind("17", 1, json!({key:"18"})).is_err());
        assert!(Operation::Reply
            .bind("17", 1, json!({"id":"p","text":"test",key:"18"}))
            .is_err());
    }
    for args in [
        json!({"id":"18"}),
        json!({"limit":0}),
        json!({"limit":11}),
        json!([]),
    ] {
        assert!(Operation::Read.bind("17", 1, args).is_err());
    }
    for args in [
        json!({"id":"p","text":"  "}),
        json!({"id":" ","text":"test"}),
        json!({"id":"😊".repeat(65),"text":"test"}),
        json!({"text":"test"}),
        json!(["test", "p"]),
    ] {
        assert!(Operation::Reply.bind("17", 1, args).is_err());
    }
}
