use super::*;
use crate::domain::{
    catalog::{StoreInfo, StoreKind},
    input_id::input_id_for_key,
    user_item_id_for_input, ContentBlock, EnvironmentRef, ItemSource, LogicalId, SessionState,
};
use crate::memory::dreaming::{consolidate, recall, DreamPolicy, MAX_BYTES, MAX_MESSAGE};
use crate::store::{
    AgentStoreCatalog, MemorySwarmStore, SwarmInputRow, SwarmSessionRow, SwarmTurnRow,
};
use serde_json::json;

const TIME: &str = "2026-10-13T13:15:47Z";

struct Fixture {
    store: MemorySwarmStore,
    history: String,
    memory: String,
}

impl Fixture {
    async fn new() -> Self {
        let store = MemorySwarmStore::new();
        let history = StoreKind::History.new_id();
        let memory = StoreKind::Memory.new_id();
        for (kind, id) in [(StoreKind::History, &history), (StoreKind::Memory, &memory)] {
            store
                .create_store(
                    kind,
                    StoreInfo {
                        id: id.clone(),
                        created_at: 1,
                        name: None,
                        metadata: None,
                    },
                )
                .await
                .unwrap();
        }
        Self {
            store,
            memory,
            history,
        }
    }

    async fn enroll(&self, logical_id: &str) -> String {
        let root = Uuid::now_v7().to_string();
        self.store
            .swarm_upsert_session(SwarmSessionRow {
                logical_id: logical_id.into(),
                root_session_id: root.clone(),
                actor_key: format!("agent/{logical_id}"),
                cwd: "/tmp".into(),
                state: SessionState::Idle,
                model: None,
                instructions: None,
                mcp_tools: Vec::new(),
                agent_id: "root".into(),
                agent: Default::default(),
                environment: EnvironmentRef::none(),
                metadata: Default::default(),
                prompt_cache_options: None,
                created_at: TIME.into(),
                last_activity_at: TIME.into(),
                last_item_seq: 0,
            })
            .await
            .unwrap();
        self.store
            .enroll_session(&self.history, logical_id, &root, 1)
            .await
            .unwrap();
        root
    }

    async fn collect(&self) -> Result<Vec<DreamSource>, StoreError> {
        collect(&self.store, &self.memory, &self.history).await
    }

    async fn append(&self, row: SwarmItemRow, status: TurnStatus) {
        self.store
            .swarm_upsert_turn(turn(&row, status))
            .await
            .unwrap();
        self.store.swarm_append_item(row).await.unwrap();
    }

    async fn accept(&self, mut row: SwarmItemRow, submission: InputSubmission) {
        // The actor retains only effective text on the item. The receipt is
        // computed before the user's original fields are merged.
        row.payload["text"] = json!(submission.effective_text());
        self.store
            .swarm_put_input(SwarmInputRow {
                logical_id: row.logical_id.clone(),
                input_id: submission.input_id.clone(),
                fingerprint: submission.fingerprint(),
                state: InputState::Accepted,
                created_at: TIME.into(),
            })
            .await
            .unwrap();
        self.store.swarm_append_item(row).await.unwrap();
    }
}

fn user(session: &str, seq: u64) -> SwarmItemRow {
    let id = Uuid::now_v7().to_string();
    SwarmItemRow {
        logical_id: session.into(),
        seq,
        item_id: user_item_id_for_input(&id),
        kind: ItemKind::Message,
        source: ItemSource::root(),
        payload: json!({"role":"user", "text":format!("remember: editor={seq}"), "inputId":id}),
        created_at: TIME.into(),
        truncated: false,
    }
}

fn submission(row: &SwarmItemRow, mode: InputMode) -> InputSubmission {
    InputSubmission {
        input_id: row.payload["inputId"].as_str().unwrap().into(),
        kind: InputKind::User,
        mode,
        text: row.payload["text"].as_str().map(str::to_owned),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

fn turn(row: &SwarmItemRow, status: TurnStatus) -> SwarmTurnRow {
    SwarmTurnRow {
        logical_id: row.logical_id.clone(),
        turn_id: turn_id_for_item(&row.item_id),
        status,
        created_at: 4,
        started_at: Some(4),
        completed_at: (!status.is_open()).then_some(5),
        usage: None,
        error: None,
        subagent_id: None,
    }
}

fn sequences(sources: &[DreamSource]) -> Vec<u64> {
    sources.iter().map(|s| s.seq).collect()
}

#[tokio::test]
async fn only_gateway_user_inputs_with_a_completed_root_turn_are_collected() {
    let f = Fixture::new().await;
    let root = f.enroll("member").await;
    for seq in 1..=18 {
        let mut row = user("member", seq);
        let mut status = TurnStatus::Completed;
        match seq {
            1 => {
                row.item_id = user_item_id_for_input(&format!("initial:{root}"));
                row.payload = json!({"role":"user", "text":"记住：语言=中文"});
            }
            2 => {
                row.item_id = ItemView::new_item_id();
                row.payload = json!({"role":"user", "text":"remember: concise"});
            }
            3 => row.kind = ItemKind::ToolCall,
            4 => row.payload["role"] = json!("assistant"),
            5 => row.source.agent_id = "child:other".into(),
            6 => row.source.task_id = Some("task".into()),
            7 => row.payload["recovered"] = json!(true),
            8 => row.truncated = true,
            9 => status = TurnStatus::Cancelled,
            10 => status = TurnStatus::Failed,
            11 => {
                let mut sub = turn(&row, status);
                sub.subagent_id = Some("child".into());
                f.store.swarm_upsert_turn(sub).await.unwrap();
                f.store.swarm_append_item(row).await.unwrap();
                continue;
            }
            12 => {
                row.item_id = user_item_id_for_input("initial:other-root");
                row.payload = json!({"role":"user", "text":"remember: wrong"});
            }
            13 => {
                // Both scheduler delivery targets derive this same UUIDv5.
                let input =
                    input_id_for_key(&LogicalId::parse("member").unwrap(), "automation:inv");
                row.item_id = user_item_id_for_input(&input);
                row.payload["inputId"] = json!(input);
            }
            14 => row.payload["inputId"] = json!(Uuid::now_v7().to_string()),
            15 => row.payload["source"] = json!("mq"),
            16 => row.kind = ItemKind::Thought,
            17 => {
                // A steer or an unproven historical opener has no matching turn.
                f.store.swarm_append_item(row).await.unwrap();
                continue;
            }
            _ => {}
        }
        f.append(row, status).await;
    }
    f.append(user("outsider", 1), TurnStatus::Completed).await;
    let sources = f.collect().await.unwrap();
    assert_eq!(sequences(&sources), [1, 2, 18]);
    assert_eq!(sources[0].text, "记住：语言=中文");
    assert!(sources.iter().all(|s| s.root_session_id == root));
    consolidate(
        &f.store,
        &f.memory,
        &f.history,
        &sources,
        20,
        DreamPolicy::manual(),
    )
    .await
    .unwrap();
    assert!(f.collect().await.unwrap().is_empty());
}

#[tokio::test]
async fn preview_reports_preferences_without_consuming_sources() {
    let f = Fixture::new().await;
    f.enroll("member").await;
    f.append(user("member", 1), TurnStatus::Completed).await;
    let sources = f.collect().await.unwrap();
    let report = consolidate(
        &f.store,
        &f.memory,
        &f.history,
        &sources,
        20,
        DreamPolicy::preview(),
    )
    .await
    .unwrap();
    assert_eq!(report.status, "preview");
    assert_eq!(report.preview.unwrap(), ["editor=1"]);
    assert_eq!(sequences(&f.collect().await.unwrap()), [1]);
    assert!(f
        .store
        .list_notes(&f.memory, None, 1)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn an_unsettled_opener_blocks_later_items_until_the_turn_finishes() {
    let f = Fixture::new().await;
    f.enroll("member").await;
    let pending = user("member", 2);
    f.append(user("member", 1), TurnStatus::Completed).await;
    f.append(pending.clone(), TurnStatus::Queued).await;
    f.append(user("member", 3), TurnStatus::Completed).await;
    assert_eq!(sequences(&f.collect().await.unwrap()), [1]);
    for status in [TurnStatus::InProgress, TurnStatus::Waiting] {
        f.store
            .swarm_upsert_turn(turn(&pending, status))
            .await
            .unwrap();
        assert_eq!(sequences(&f.collect().await.unwrap()), [1]);
    }
    f.store
        .swarm_upsert_turn(turn(&pending, TurnStatus::Failed))
        .await
        .unwrap();
    assert_eq!(sequences(&f.collect().await.unwrap()), [1, 3]);
}

#[tokio::test]
async fn acceptance_before_reservation_blocks_but_a_known_steer_is_skipped() {
    let f = Fixture::new().await;
    f.enroll("member").await;
    for (seq, mode) in [(1, InputMode::Steer), (2, InputMode::Turn)] {
        let row = user("member", seq);
        let input = submission(&row, mode);
        f.accept(row, input).await;
    }
    f.append(user("member", 3), TurnStatus::Completed).await;
    assert!(f.collect().await.unwrap().is_empty());
    let pending = f
        .store
        .swarm_items_after("member", 1, 1)
        .await
        .unwrap()
        .remove(0);
    f.store
        .swarm_upsert_turn(turn(&pending, TurnStatus::Completed))
        .await
        .unwrap();
    assert_eq!(sequences(&f.collect().await.unwrap()), [2, 3]);
}

#[tokio::test]
async fn rich_steers_do_not_block_a_later_completed_forget_across_page_boundaries() {
    let f = Fixture::new().await;
    f.enroll("member").await;
    f.append(user("member", 1), TurnStatus::Completed).await;
    for seq in 2..=4 {
        let row = user("member", seq);
        let mut input = submission(&row, InputMode::Steer);
        match seq {
            2 => input.original_draft = Some("draft".into()),
            3 => input.attachments.push(ContentBlock::text("attachment")),
            _ => input.plugin_selections.push("tool".into()),
        }
        f.accept(row, input).await;
    }
    for seq in 5..=u64::from(PAGE) {
        let mut row = user("member", seq);
        row.payload["role"] = json!("assistant");
        f.store.swarm_append_item(row).await.unwrap();
    }
    assert_eq!(sequences(&f.collect().await.unwrap()), [1]);
    let seq = u64::from(PAGE) + 1;
    let mut forget = user("member", seq);
    forget.payload["text"] = json!("forget: editor");
    f.append(forget, TurnStatus::Completed).await;
    let sources = f.collect().await.unwrap();
    assert_eq!(sequences(&sources), [1, seq]);
    let report = consolidate(
        &f.store,
        &f.memory,
        &f.history,
        &sources,
        20,
        DreamPolicy::manual(),
    )
    .await
    .unwrap();
    assert_eq!((report.processed, report.forgotten), (2, 1));
    assert!(recall(&f.store, &f.memory, &f.history)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn ambiguous_opener_waits_for_its_own_reservation_and_completion() {
    let f = Fixture::new().await;
    f.enroll("member").await;
    let row = user("member", 1);
    let mut input = submission(&row, InputMode::Turn);
    input.original_draft = Some("draft".into());
    f.accept(row.clone(), input).await;
    // No independent completed opener in this root yet.
    f.enroll("elsewhere").await;
    f.append(user("elsewhere", 1), TurnStatus::Completed).await;
    let sources = f.collect().await.unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].session_id, "elsewhere");
    f.store
        .swarm_upsert_turn(turn(&row, TurnStatus::Queued))
        .await
        .unwrap();
    f.append(user("member", 2), TurnStatus::Completed).await;
    assert_eq!(f.collect().await.unwrap().len(), 1);
    f.store
        .swarm_upsert_turn(turn(&row, TurnStatus::Completed))
        .await
        .unwrap();
    let sources = f.collect().await.unwrap();
    assert_eq!(
        sources
            .iter()
            .filter(|s| s.session_id == "member")
            .map(|s| s.seq)
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[tokio::test]
async fn chronological_merge_preserves_per_session_sequence_on_clock_rollback() {
    let f = Fixture::new().await;
    f.enroll("first").await;
    f.enroll("second").await;
    let mut earlier = user("first", 2);
    earlier.created_at = "2026-10-13T13:10:00Z".into();
    let mut second = user("second", 1);
    second.created_at = "2026-10-13T21:15:46.999+08:00".into();
    f.append(user("first", 1), TurnStatus::Completed).await;
    f.append(earlier, TurnStatus::Completed).await;
    f.append(second, TurnStatus::Completed).await;
    let sources = f.collect().await.unwrap();
    assert_eq!(sources[0].session_id, "second");
    assert_eq!(sequences(&sources), [1, 1, 2]);
}

#[tokio::test]
async fn hard_scan_limits_fail_instead_of_publishing_an_incomplete_history() {
    let f = Fixture::new().await;
    for n in 0..=MAX_MEMBERS {
        f.enroll(&format!("session-{n}")).await;
    }
    assert!(matches!(f.collect().await, Err(StoreError::Conflict(_))));
    let mut scan = Scan {
        rows: MAX_ROWS,
        ..Default::default()
    };
    assert!(matches!(
        scan.charge(&user("s", 1)),
        Err(StoreError::Conflict(_))
    ));
    let mut scan = Scan {
        payload_bytes: MAX_PAYLOAD_BYTES,
        ..Default::default()
    };
    assert!(matches!(
        scan.charge(&user("s", 1)),
        Err(StoreError::Conflict(_))
    ));
}

#[tokio::test]
async fn extraction_budgets_yield_a_global_prefix_and_resume_after_publication() {
    let f = Fixture::new().await;
    f.enroll("member").await;
    for seq in 1..=17 {
        let mut row = user("member", seq);
        row.payload["text"] = match seq {
            1 => json!(format!(
                "{:width$}",
                "remember: editor=vim",
                width = MAX_MESSAGE
            )),
            17 => json!("forget: editor"),
            _ => json!("a".repeat(MAX_MESSAGE)),
        };
        f.append(row, TurnStatus::Completed).await;
    }
    let sources = f.collect().await.unwrap();
    let report = consolidate(
        &f.store,
        &f.memory,
        &f.history,
        &sources,
        20,
        DreamPolicy::manual(),
    )
    .await
    .unwrap();
    assert_eq!((report.processed, report.input_bytes), (16, MAX_BYTES));
    assert!(report.budget_exhausted);
    let next = f.collect().await.unwrap();
    assert_eq!(sequences(&next), [17]);
    let final_pass = consolidate(
        &f.store,
        &f.memory,
        &f.history,
        &next,
        21,
        DreamPolicy::manual(),
    )
    .await
    .unwrap();
    assert_eq!((final_pass.processed, final_pass.forgotten), (1, 1));
    assert!(!final_pass.budget_exhausted);
}

#[tokio::test]
async fn item_limit_reports_a_probe_only_when_another_eligible_input_exists() {
    let f = Fixture::new().await;
    f.enroll("member").await;
    for seq in 1..=MAX_NEW as u64 {
        f.append(user("member", seq), TurnStatus::Completed).await;
    }
    let report = consolidate(
        &f.store,
        &f.memory,
        &f.history,
        &f.collect().await.unwrap(),
        20,
        DreamPolicy::preview(),
    )
    .await
    .unwrap();
    assert_eq!(report.processed, MAX_NEW);
    assert!(!report.budget_exhausted);
    let probe = MAX_NEW as u64 + 1;
    f.append(user("member", probe), TurnStatus::Completed).await;
    let report = consolidate(
        &f.store,
        &f.memory,
        &f.history,
        &f.collect().await.unwrap(),
        21,
        DreamPolicy::manual(),
    )
    .await
    .unwrap();
    assert_eq!(report.processed, MAX_NEW);
    assert!(report.budget_exhausted);
    assert_eq!(sequences(&f.collect().await.unwrap()), [probe]);
}
