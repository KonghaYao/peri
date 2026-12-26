use super::*;

#[tokio::test]
async fn dreams_only_consume_enrolled_completed_prompts_and_keep_manual_notes_separate() {
    let api = Api::new(true);
    let history = api.create(HISTORY, json!({})).await;
    let memory = api.store(MEMORY).await;
    let body = json!({"history_store_id":id(&history)});
    let recall = format!("{memory}/recall?history_store_id={}", id(&history));
    let dreams = format!("{memory}/dreams");
    let user = api
        .create(SESSIONS, json!({"input":"记住：语言=中文"}))
        .await;
    let _outside = api
        .create(SESSIONS, json!({"input":"remember: editor=vim"}))
        .await;
    let manual = api
        .create(
            &format!("{memory}/notes"),
            json!({"path":"user.md","content":"user-owned"}),
        )
        .await;
    assert_eq!(
        api.update(&dreams, body.clone()).await["status"],
        "unchanged"
    );
    api.update(
        &format!("{HISTORY}/{}/sessions", id(&history)),
        json!({"session_id":id(&user)}),
    )
    .await;
    let preview = api
        .update(
            &dreams,
            json!({"history_store_id":id(&history),"preview":true}),
        )
        .await;
    assert_eq!(preview["status"], "preview");
    assert_eq!(preview["preview"], json!(["语言=中文"]));
    assert_eq!(api.get(&recall).await["data"], json!([]));
    let pass = api.update(&dreams, body.clone()).await;
    assert_eq!(pass["status"], "published", "{pass}");
    assert_eq!(pass["remembered"], 1);
    assert_eq!(api.get(&recall).await["data"], json!(["语言=中文"]));
    assert_eq!(
        api.get(&format!("{memory}/notes/{}", id(&manual))).await,
        manual
    );
    assert_eq!(
        api.update(&dreams, body.clone()).await["status"],
        "unchanged"
    );
    let second = api.store(MEMORY).await;
    assert_eq!(
        api.get(&format!(
            "{second}/recall?history_store_id={}",
            id(&history)
        ))
        .await["data"],
        json!([])
    );
    api.call(
        Method::POST,
        &dreams,
        json!({"history_store_id":id(&history),"text":"remember: fake=yes"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let note = format!("{memory}/notes/{}", pass["note_id"].as_str().unwrap());
    api.update(
        &note,
        json!({"expected_revision":1,"content":"manual edit"}),
    )
    .await;
    api.call(Method::GET, &recall, Value::Null, StatusCode::CONFLICT)
        .await;
    api.call(Method::POST, &dreams, body, StatusCode::CONFLICT)
        .await;
    assert_eq!(api.get(&note).await["content"], "manual edit");
}
