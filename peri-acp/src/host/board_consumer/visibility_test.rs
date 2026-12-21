use super::*;
use peri_acp_types::messages::ContentBlock;
use peri_acp_types::session_resources::HistoryWindowTailExpectation;
use std::sync::atomic::{AtomicUsize, Ordering};

fn binding() -> Binding {
    Binding {
        task_id: "12".into(),
        created_at: "2026-12-20T01:02:03Z".into(),
        thread_id: Uuid::now_v7().to_string(),
        parent_id: "coordinator".into(),
        epoch: 3,
        started_at: "2026-12-20T01:02:04Z".into(),
        finished_at: None,
        initialized: true,
    }
}

#[tokio::test]
async fn reset_board_cannot_reuse_old_numeric_binding() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let b = binding();
    std::fs::create_dir(dir.join("workers")).unwrap();
    std::fs::write(dir.join("workers/12.json"), serde_json::to_vec(&b).unwrap()).unwrap();
    assert_eq!(
        lookup(dir, "12", &b.created_at).await.unwrap().thread_id,
        b.thread_id
    );
    assert!(lookup(dir, "12", "another-origin").await.is_none());
    assert!(lookup(dir, "12", "").await.is_none());
    assert!(lookup(dir, "../workers/12", &b.created_at).await.is_none());
}

#[test]
fn only_hidden_board_child_of_original_parent_matches() {
    let b = binding();
    let mut meta = ThreadMeta::new_at("/project", peri_time::now_wall());
    meta.id = b.thread_id.clone();
    meta.parent_thread_id = Some(b.parent_id.clone());
    meta.title = Some(format!("workflow:board:task:{}", b.task_id));
    meta.hidden = true;
    assert!(owned_child(&b, &meta));
    meta.hidden = false;
    assert!(!owned_child(&b, &meta));
    meta.hidden = true;
    meta.parent_thread_id = Some("observer".into());
    assert!(!owned_child(&b, &meta));
    meta.parent_thread_id = Some(b.parent_id.clone());
    meta.title = Some("workflow:board:task:13".into());
    assert!(!owned_child(&b, &meta));
    meta.title = Some(format!("workflow:board:task:{}", b.task_id));
    meta.id = Uuid::now_v7().to_string();
    assert!(!owned_child(&b, &meta));
}

#[test]
fn public_status_is_local_to_board_and_epoch_and_drops_on_cancellation() {
    let dir = PathBuf::from(Uuid::new_v4().to_string());
    let events = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&events);
    let b = binding();
    let guard = register(
        &dir,
        &b.task_id,
        b.epoch,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }),
    );
    let update = guard.progress();
    update("Read");
    update("Read");
    let owner = worker(&dir, &b.parent_id, b.clone()).unwrap();
    assert!(owner.active);
    assert_eq!(owner.activity.as_deref(), Some("Read"));
    assert_eq!(owner.session_id, b.thread_id);
    let pending = Binding {
        initialized: false,
        ..b.clone()
    };
    assert!(worker(&dir, &b.parent_id, pending)
        .unwrap()
        .session_id
        .is_empty());
    let observer = worker(&dir, "observer", b.clone()).unwrap();
    assert!(observer.session_id.is_empty());
    assert_eq!(observer.agent_id, owner.agent_id);
    assert!(
        !worker(Path::new("elsewhere"), "observer", b.clone())
            .unwrap()
            .active
    );
    let mut stale = b.clone();
    stale.epoch -= 1;
    assert!(!worker(&dir, "observer", stale).unwrap().active);
    update("Read(path = 'private')");
    assert_eq!(
        worker(&dir, "observer", b.clone())
            .unwrap()
            .activity
            .as_deref(),
        Some("tool")
    );
    drop(guard);
    update("running");
    assert!(!worker(&dir, "observer", b).unwrap().active);
    assert_eq!(events.load(Ordering::Relaxed), 4);
}

#[test]
fn retired_guard_cannot_remove_a_new_registration() {
    let dir = PathBuf::from(Uuid::new_v4().to_string());
    let b = binding();
    let first = register(&dir, &b.task_id, b.epoch, Arc::new(|| {}));
    let late_callback = first.progress();
    let second = register(&dir, &b.task_id, b.epoch, Arc::new(|| {}));
    drop(first);
    (second.progress())("running");
    late_callback("Bash");
    assert_eq!(
        worker(&dir, "observer", b).unwrap().activity.as_deref(),
        Some("running")
    );
}

#[test]
fn settled_duration_stops_and_handles_backwards_wall_clock() {
    let dir = Path::new("offline");
    let mut b = binding();
    b.finished_at = Some("2026-12-20T01:02:05.250Z".into());
    let w = worker(dir, "observer", b.clone()).unwrap();
    assert_eq!(w.elapsed_ms, 1250);
    assert!(!w.active);
    b.finished_at = Some("2026-12-20T01:02:03Z".into());
    assert_eq!(worker(dir, "observer", b).unwrap().elapsed_ms, 0);
}

#[test]
fn history_never_echoes_tool_payloads_reasoning_or_system_data() {
    let reply = BaseMessage::ai_from_blocks(vec![
        ContentBlock::text("visible\x1b\n"),
        ContentBlock::reasoning("private"),
        ContentBlock::tool_use("id", "Read", serde_json::json!({"path":"private"})),
        ContentBlock::tool_result("id", vec![ContentBlock::text("private")], false),
        ContentBlock::tool_use("id2", "Read(private)", serde_json::Value::Null),
    ]);
    assert_eq!(
        visible_text(&reply),
        Some(("assistant", "visible\n\n· Read\n· tool".into()))
    );
    let input = BaseMessage::human("task<system-reminder>private</system-reminder>");
    assert_eq!(visible_text(&input), Some(("user", "task".into())));
    assert!(visible_text(&BaseMessage::system("private")).is_none());
    assert!(visible_text(&BaseMessage::tool_result("id", "private")).is_none());
    let huge = HistoryWindowEntry::Oversized {
        entry_id: MessageId::new(),
        position: 9,
        total_bytes: 1_000_000,
        role: HistoryEntryRole::Tool,
    };
    assert!(project(&huge).is_none());
}

#[test]
fn cursor_is_bounded_and_pinned_to_one_child_and_committed_tail() {
    let thread = Uuid::now_v7().to_string();
    let tail = HistoryCommittedTail::new(&thread, MessageId::new(), i64::MAX as u64);
    let anchor = MessageId::new();
    let token = encode_cursor(&tail, anchor).unwrap();
    assert!(token.len() <= 128);
    let page = plan(&thread, Some(&token), 20).unwrap();
    assert_eq!(page.tail, HistoryWindowTailExpectation::Fixed(Some(tail)));
    assert_eq!(page.anchor, Some(anchor));
    assert!(!page.include_anchor);
    assert_eq!((page.before_limit, page.after_limit), (20, 0));
    assert_eq!(page.byte_budget, PAGE_BYTES);
    assert!(plan(&Uuid::now_v7().to_string(), Some(&token), 20).is_none());
    assert!(plan(&thread, Some(&format!("{token}:")), 20).is_none());
    assert!(plan(&thread, Some("malformed"), 20).is_none());
    let overflow = token.replace(&i64::MAX.to_string(), &u64::MAX.to_string());
    assert!(plan(&thread, Some(&overflow), 20).is_none());
    let first = plan(&thread, None, usize::MAX).unwrap();
    assert_eq!(first.tail, HistoryWindowTailExpectation::Current);
    assert_eq!(first.before_limit, 99);
}
