use super::*;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session::EnqueueUserInputRequest;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

const QUESTION: &str = "Investigate the history restore stall";
const TITLE: &str = "Investigate history restore stall";

async fn assert_delivered_input_names_session(queued: bool) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let mut server = mockito::Server::new_async().await;
    let mock = server.mock("POST", mockito::Matcher::Any)
        .with_header("content-type", "text/event-stream")
        .with_body_from_request(move |req| {
            let body: serde_json::Value = serde_json::from_slice(req.body().unwrap()).unwrap();
            let text = if req.utf8_lossy_body().unwrap().contains("<session_title_directive>") {
                let messages = body["messages"].as_array().unwrap();
                assert_eq!(messages.len(), 2);
                assert!(messages[1]["content"].to_string().contains(QUESTION));
                assert!(body["tools"].is_null());
                seen.fetch_add(1, Ordering::SeqCst);
                json!({"title": TITLE}).to_string()
            } else {
                "done".to_owned()
            };
            let frame = json!({"id":"title-test", "choices":[{"index":0, "delta":{"content":text}, "finish_reason":"stop"}]});
            format!("data: {frame}\n\ndata: [DONE]\n\n").into_bytes()
        }).create_async().await;
    let url = server.url();
    let h = ActivationHarness::assemble(&url, server, mock).await;
    assert!(h
        .cfg
        .session_resources
        .load_session_meta(&h.session_id)
        .await
        .unwrap()
        .title
        .is_none());

    if queued {
        let mailbox = crate::host::user_input::ensure_mailbox(&h.session_id, &h.cfg, &h.transport)
            .await
            .unwrap();
        mailbox
            .enqueue(&EnqueueUserInputRequest {
                session_id: h.session_id.clone(),
                generation: mailbox.generation().into(),
                command_id: "enqueue-title".into(),
                input_id: uuid::Uuid::new_v4().to_string(),
                content: MessageContent::text(QUESTION),
                original_draft: QUESTION.into(),
                plugin_selections: vec![],
            })
            .await
            .unwrap();
        crate::host::user_input::schedule_mailbox(
            &h.session_id,
            &h.sessions,
            &h.locks,
            &h.cfg,
            &h.transport,
            &h.sender,
        );
    } else {
        crate::host::dispatch_prompt_turn(
            json!({"sessionId": h.session_id, "message": {"role": "user", "content": QUESTION}}),
            crate::host::PromptOrigin::User,
            None,
            &h.sessions,
            &h.locks,
            &h.transport,
            &h.cfg,
            &h.sender,
        )
        .await
        .unwrap();
    }

    tokio::time::timeout(Duration::from_secs(8), async {
        while !h
            .recorded
            .notifications()
            .iter()
            .any(|(_, p)| p["update"]["title"] == TITLE)
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("the persisted title must reach the client");
    assert_eq!(
        h.cfg
            .session_resources
            .load_session_meta(&h.session_id)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some(TITLE)
    );
    let list = crate::host::requests::handle_request(
        "session/list",
        &json!({}),
        &h.cfg,
        &mut *h.sessions.lock().await,
        &h.transport,
    )
    .await
    .unwrap();
    assert!(list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["sessionId"] == h.session_id && row["title"] == TITLE));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn session_title_from_acp_prompt() {
    assert_delivered_input_names_session(false).await;
}

#[tokio::test]
async fn session_title_from_tui_mailbox_delivery() {
    assert_delivered_input_names_session(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_generated_title_is_rejected_by_an_existing_title() {
    use peri_acp_types::session_resources::SessionMetaPatch;

    let (seen, started) = tokio::sync::oneshot::channel();
    let seen = std::sync::Mutex::new(Some(seen));
    let (release, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let mut server = mockito::Server::new_async().await;
    let mock = server.mock("POST", mockito::Matcher::Any)
        .with_header("content-type", "text/event-stream")
        .with_body_from_request(move |req| {
            let text = if req.utf8_lossy_body().unwrap().contains("<session_title_directive>") {
                counted.fetch_add(1, Ordering::SeqCst);
                if let Some(seen) = seen.lock().unwrap().take() {
                    let _ = seen.send(());
                    let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(5));
                }
                json!({"title": TITLE}).to_string()
            } else {
                "done".to_owned()
            };
            let frame = json!({"id":"late-title", "choices":[{"index":0, "delta":{"content":text}, "finish_reason":"stop"}]});
            format!("data: {frame}\n\ndata: [DONE]\n\n").into_bytes()
        }).create_async().await;
    let url = server.url();
    let h = ActivationHarness::assemble(&url, server, mock).await;
    let slot = h
        .sessions
        .lock()
        .await
        .get_mut(&h.session_id)
        .unwrap()
        .title
        .get_or_insert_with(Default::default)
        .slot
        .clone();
    let naming = crate::host::session_title::SessionTitle::new(
        slot.clone(),
        &h.session_id,
        &h.cfg,
        &h.transport,
        true,
    );
    naming.observe(&MessageContent::text(QUESTION));
    drop(naming);
    tokio::time::timeout(Duration::from_secs(5), started)
        .await
        .unwrap()
        .unwrap();

    // A manual title lands through the store while generation is still in flight. This path
    // does not cancel the worker (unlike `session/rename`), so the late result really reaches
    // the commit point.
    let manual = "My release notes";
    h.cfg
        .session_resources
        .update_session_meta(
            &h.session_id,
            &SessionMetaPatch {
                title: Some(Some(manual.to_owned())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while Arc::strong_count(&slot) > 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the stale worker should settle");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the generated result must have reached the commit point"
    );
    let names: Vec<_> = h
        .recorded
        .notifications()
        .iter()
        .filter_map(|(_, p)| p["update"]["title"].as_str().map(str::to_owned))
        .collect();
    assert!(
        names.is_empty(),
        "a rejected late title must not be published"
    );
    assert_eq!(
        h.cfg
            .session_resources
            .load_session_meta(&h.session_id)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some(manual)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_title_in_flight_cannot_replace_manual_rename() {
    let (seen, started) = tokio::sync::oneshot::channel();
    let seen = std::sync::Mutex::new(Some(seen));
    let (release, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    let mut server = mockito::Server::new_async().await;
    let mock = server.mock("POST", mockito::Matcher::Any)
        .with_header("content-type", "text/event-stream")
        .with_body_from_request(move |_| {
            if let Some(seen) = seen.lock().unwrap().take() {
                let _ = seen.send(());
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(5));
            }
            let frame = json!({"id":"late-title", "choices":[{"index":0, "delta":{"content":json!({"title":TITLE}).to_string()}, "finish_reason":"stop"}]});
            format!("data: {frame}\n\ndata: [DONE]\n\n").into_bytes()
        }).create_async().await;
    let url = server.url();
    let h = ActivationHarness::assemble(&url, server, mock).await;
    let slot = h
        .sessions
        .lock()
        .await
        .get_mut(&h.session_id)
        .unwrap()
        .title
        .get_or_insert_with(Default::default)
        .slot
        .clone();
    let naming = crate::host::session_title::SessionTitle::new(
        slot.clone(),
        &h.session_id,
        &h.cfg,
        &h.transport,
        true,
    );
    naming.observe(&MessageContent::text(QUESTION));
    drop(naming);
    tokio::time::timeout(Duration::from_secs(5), started)
        .await
        .unwrap()
        .unwrap();
    let manual = "My release notes";
    crate::host::requests::handle_request(
        "session/rename",
        &json!({"sessionId": h.session_id,"title":manual}),
        &h.cfg,
        &mut *h.sessions.lock().await,
        &h.transport,
    )
    .await
    .unwrap();
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        // The attached session and this test retain one Arc each.
        while Arc::strong_count(&slot) > 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the stale worker should settle");
    let names: Vec<_> = h
        .recorded
        .notifications()
        .iter()
        .filter_map(|(_, p)| p["update"]["title"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(names, vec![manual]);
    assert_eq!(
        h.cfg
            .session_resources
            .load_session_meta(&h.session_id)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some(manual)
    );
}

/// 冻结的 `SessionTitle=false` 在两条 ingress 之前短路：不发模型请求、不落标题；
/// 之后的配置变化与恢复轮次不重新解释（ARC-FROZEN-001）。手动改名仍可用。
#[tokio::test]
async fn session_title_disabled_by_frozen_meta_harness_makes_no_request() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("POST", mockito::Matcher::Any)
        .with_header("content-type", "text/event-stream")
        .with_body_from_request(move |req| {
            let text = if req
                .utf8_lossy_body()
                .unwrap()
                .contains("<session_title_directive>")
            {
                counted.fetch_add(1, Ordering::SeqCst);
                json!({"title": TITLE}).to_string()
            } else {
                "done".to_owned()
            };
            let frame = json!({"id":"disabled-title", "choices":[{"index":0, "delta":{"content":text}, "finish_reason":"stop"}]});
            format!("data: {frame}\n\ndata: [DONE]\n\n").into_bytes()
        })
        .create_async()
        .await;
    let url = server.url();
    let h = ActivationHarness::assemble_with_meta_harness(
        &url,
        server,
        mock,
        Some(HashMap::from([
            ("SessionTitle".to_string(), false),
            ("Prediction".to_string(), false),
        ])),
    )
    .await;

    // 会话准入后修改部署配置：冻结值仍是唯一的判据。
    h.cfg.peri_config.write().config.meta_harness =
        Some(HashMap::from([("SessionTitle".to_string(), true)]));

    crate::host::dispatch_prompt_turn(
        json!({"sessionId": h.session_id, "message": {"role": "user", "content": QUESTION}}),
        crate::host::PromptOrigin::User,
        None,
        &h.sessions,
        &h.locks,
        &h.transport,
        &h.cfg,
        &h.sender,
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "关闭后不得发起标题模型请求"
    );
    assert!(
        h.cfg
            .session_resources
            .load_session_meta(&h.session_id)
            .await
            .unwrap()
            .title
            .is_none(),
        "关闭后不得自动写入标题"
    );
    assert!(
        h.recorded
            .notifications()
            .iter()
            .all(|(_, p)| p["update"]["title"].is_null()),
        "关闭后不得发布自动标题通知"
    );

    // 手动命名不走自动标题策略。
    let manual = "Manual name";
    crate::host::requests::handle_request(
        "session/rename",
        &json!({"sessionId": h.session_id, "title": manual}),
        &h.cfg,
        &mut *h.sessions.lock().await,
        &h.transport,
    )
    .await
    .unwrap();
    assert_eq!(
        h.cfg
            .session_resources
            .load_session_meta(&h.session_id)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some(manual)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
