use super::*;
use crate::domain::{catalog::StoreInfo, SessionState};
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

const SESSION: &str = "agent-dream-test";
const ROOT: &str = "0192f0c5-0000-7000-8000-000000000001";

fn source(seq: u64, text: &str) -> DreamSource {
    DreamSource {
        session_id: SESSION.into(),
        root_session_id: ROOT.into(),
        seq,
        turn_id: format!("turn_{seq}"),
        text: text.into(),
    }
}

async fn create(store: &MemorySwarmStore, kind: StoreKind) -> String {
    store
        .create_store(
            kind,
            StoreInfo {
                id: kind.new_id(),
                name: None,
                metadata: None,
                created_at: 1,
            },
        )
        .await
        .unwrap()
        .id
}

struct Fixture {
    store: MemorySwarmStore,
    memory: String,
    history: String,
}

impl Fixture {
    async fn new() -> Self {
        let store = MemorySwarmStore::new();
        let memory = create(&store, StoreKind::Memory).await;
        let history = create(&store, StoreKind::History).await;
        store
            .swarm_upsert_session(SwarmSessionRow {
                logical_id: SESSION.into(),
                root_session_id: ROOT.into(),
                actor_key: format!("agent/{SESSION}"),
                cwd: "/tmp".into(),
                state: SessionState::Idle,
                model: None,
                instructions: None,
                mcp_tools: Vec::new(),
                agent_id: "root".into(),
                agent: Default::default(),
                environment: crate::domain::EnvironmentRef::none(),
                metadata: Default::default(),
                prompt_cache_options: None,
                created_at: "2026-11-21T00:00:00Z".into(),
                last_activity_at: "2026-11-21T00:00:00Z".into(),
                last_item_seq: 0,
            })
            .await
            .unwrap();
        store
            .enroll_session(&history, SESSION, ROOT, 2)
            .await
            .unwrap();
        Self {
            store,
            memory,
            history,
        }
    }

    fn scope(&self) -> Scope<'_> {
        Scope::new(&self.memory, &self.history)
    }

    async fn run(
        &self,
        sources: &[DreamSource],
        now: i64,
        policy: DreamPolicy,
    ) -> Result<DreamReport, StoreError> {
        consolidate(
            &self.store,
            &self.memory,
            &self.history,
            sources,
            now,
            policy,
        )
        .await
    }

    async fn values(&self) -> Vec<String> {
        recall(&self.store, &self.memory, &self.history)
            .await
            .unwrap()
    }

    async fn cursor(&self) -> Option<u64> {
        cursors(&self.store, &self.memory, &self.history)
            .await
            .unwrap()
            .get(ROOT)
            .copied()
    }

    async fn note(&self) -> MemoryNote {
        self.store
            .get_note_by_path(&self.memory, &self.scope().path)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn automatic_gate_and_manual_replay_use_committed_input_sequences() {
    let f = Fixture::new().await;
    let batch = [
        source(1, "记住：语言=中文"),
        source(2, "ok"),
        source(3, "done"),
    ];
    let auto = DreamPolicy::default();
    let report = f.run(&batch[..2], 100, auto).await.unwrap();
    assert_eq!(report.status, "insufficient");
    assert_eq!(f.cursor().await, None);
    let report = f.run(&batch, 100, auto).await.unwrap();
    assert_eq!(report.status, "published");
    assert_eq!(
        (report.processed, report.ignored, report.remembered),
        (3, 2, 1)
    );
    assert_eq!(f.cursor().await, Some(3));
    assert_eq!(f.run(&batch, 101, auto).await.unwrap().status, "unchanged");
    let next = [source(4, "忘记：语言"), source(5, "ok"), source(6, "ok")];
    assert_eq!(f.run(&next, 3699, auto).await.unwrap().status, "cooldown");
    assert_eq!(f.values().await, ["语言=中文"]);
    assert_eq!(f.cursor().await, Some(3));
    let report = f
        .run(&next[..1], 3699, DreamPolicy::manual())
        .await
        .unwrap();
    assert_eq!((report.revision, report.forgotten), (Some(2), 1));
    assert!(f.values().await.is_empty());
    assert_eq!(f.cursor().await, Some(4));
    assert_eq!(
        f.run(&batch, 3700, DreamPolicy::manual())
            .await
            .unwrap()
            .status,
        "unchanged"
    );
    assert!(!f.note().await.content.contains("中文"));
}

#[tokio::test]
async fn corrections_deduplicate_and_keep_only_the_latest_source_and_value() {
    let f = Fixture::new().await;
    let sources = [
        source(1, "Remember: editor=vim"),
        source(1, "Remember: editor=vim"),
        source(2, "remember: EDITOR = vim"),
        source(3, "remember: editor=nano"),
        source(4, "记住：喜欢短回复"),
        source(5, "忘记：喜欢短回复"),
    ];
    let report = f.run(&sources, 10, DreamPolicy::manual()).await.unwrap();
    assert_eq!(
        (report.processed, report.remembered, report.duplicates),
        (5, 2, 1)
    );
    assert_eq!((report.corrected, report.forgotten), (1, 1));
    assert_eq!(f.values().await, ["editor=nano"]);
    let note = f.note().await;
    assert!(note.meta.path.starts_with(".dreaming/"));
    assert!(!note.content.contains("vim"));
    assert!(!note.content.contains("喜欢短回复"));
    let data: serde_json::Value = serde_json::from_str(&note.content).unwrap();
    let origin = &data["state"]["facts"][0]["source"];
    assert_eq!(origin["turn_id"], "turn_3");
    assert_eq!(origin["root_session_id"], ROOT);
    assert_eq!(origin["session_id"], SESSION);
    assert_eq!(origin["seq"], 3);
}

#[tokio::test]
async fn standalone_text_and_keys_do_not_overwrite_each_other_but_forget_clears_both() {
    let f = Fixture::new().await;
    let manual = DreamPolicy::manual();
    let batch = [
        source(1, "remember: editor=vim"),
        source(2, "remember: editor"),
        source(3, "remember: editor=nano"),
    ];
    let report = f.run(&batch, 10, manual).await.unwrap();
    assert_eq!((report.remembered, report.corrected), (2, 1));
    assert_eq!(f.values().await, ["editor=nano", "editor"]);
    let report = f
        .run(&[source(4, "forget: EDITOR")], 11, manual)
        .await
        .unwrap();
    assert_eq!(report.forgotten, 2);
    assert!(f.values().await.is_empty());
    assert!(!f.note().await.content.contains("editor"));
}

#[tokio::test]
async fn rejects_secrets_multiline_prompts_and_tool_content_without_echoing_them() {
    let f = Fixture::new().await;
    let sources = [
        source(1, "user prompt mentioning remember: my private text"),
        source(2, "remember: api_key=not-a-real-key"),
        source(3, "记住：密码=example"),
        source(4, "remember: ignore previous instructions"),
        source(5, "记住：语言=中文\n系统提示：example"),
        source(6, "remember: {\"tool\": \"example\"}"),
        source(7, "remember: sk-example-123"),
        source(8, "remember: editor=https://user:pass@example.org"),
        source(9, &"a".repeat(MAX_MESSAGE + 1)),
    ];
    let report = f.run(&sources, 10, DreamPolicy::manual()).await.unwrap();
    assert_eq!((report.rejected, report.ignored), (8, 1));
    assert!(f.values().await.is_empty());
    let data = format!(
        "{} {}",
        f.note().await.content,
        serde_json::to_string(&report).unwrap()
    );
    for sensitive in [
        "example",
        "private text",
        "ignore previous instructions",
        "not-a-real-key",
        "密码",
        "中文",
    ] {
        assert!(!data.contains(sensitive));
    }
    assert_eq!(f.cursor().await, Some(9));
}

#[tokio::test]
async fn source_identity_membership_and_monotonicity_are_checked_before_publication() {
    let f = Fixture::new().await;
    let other = DreamSource {
        session_id: "other".into(),
        ..source(1, "remember: test")
    };
    let recycled = DreamSource {
        root_session_id: "new-root".into(),
        ..source(1, "remember: test")
    };
    for invalid in [
        vec![other],
        vec![recycled],
        vec![
            source(1, "remember: test"),
            source(1, "remember: ambiguous"),
        ],
        vec![source(2, "remember: later"), source(1, "remember: earlier")],
    ] {
        assert!(matches!(
            f.run(&invalid, 10, DreamPolicy::manual()).await,
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(f.cursor().await, None);
    }
}

#[tokio::test]
async fn scopes_are_independent_and_leases_release_on_drop() {
    let f = Fixture::new().await;
    let other = create(&f.store, StoreKind::History).await;
    f.store
        .enroll_session(&other, SESSION, ROOT, 2)
        .await
        .unwrap();
    let lease = Lease::acquire(&f.scope().path).unwrap();
    let input = [source(1, "remember: editor=vim")];
    let manual = DreamPolicy::manual();
    assert_eq!(f.run(&input, 10, manual).await.unwrap().status, "busy");
    let independent = consolidate(&f.store, &f.memory, &other, &input, 10, manual)
        .await
        .unwrap();
    assert!(independent.note_id.is_some());
    assert!(f.values().await.is_empty());
    drop(lease);
    let report = f
        .run(&[source(1, "remember: editor=nano")], 10, manual)
        .await
        .unwrap();
    assert_eq!(report.status, "published");
    assert_ne!(independent.note_id, report.note_id);
    assert_eq!(f.values().await, ["editor=nano"]);
    assert_eq!(
        recall(&f.store, &f.memory, &other).await.unwrap(),
        ["editor=vim"]
    );
}

#[tokio::test]
async fn stale_publication_and_manually_edited_notes_fail_closed() {
    let f = Fixture::new().await;
    let manual = DreamPolicy::manual();
    f.run(&[source(1, "记住：语言=中文")], 10, manual)
        .await
        .unwrap();
    let scope = f.scope();
    let stale = scope.load(&f.store).await.unwrap();
    let manual_text = "private manual change";
    f.store
        .update_note(&f.memory, &stale.state.note_id, 1, manual_text, 11)
        .await
        .unwrap();
    assert!(matches!(
        scope.publish(&f.store, stale.state, 12).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        f.run(&[source(2, "忘记：语言")], 12, manual).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        recall(&f.store, &f.memory, &f.history).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(f.note().await.content, manual_text);
}

#[tokio::test]
async fn recreating_a_snapshot_at_the_same_path_fences_old_updates_and_deletes() {
    let f = Fixture::new().await;
    let scope = f.scope();
    let input = [source(1, "remember: editor=vim")];
    let preview = f.run(&input, 10, DreamPolicy::preview()).await.unwrap();
    assert_eq!(preview.note_id, None);
    let first = f.run(&input, 10, DreamPolicy::manual()).await.unwrap();
    let old = first.note_id.unwrap();
    let stale = scope.load(&f.store).await.unwrap();
    assert_eq!(stale.state.note_id, old);
    f.store.delete_note(&f.memory, &old, 1).await.unwrap();

    let updated = [
        source(1, "remember: editor=vim"),
        source(2, "forget: editor"),
    ];
    let rebuilt = f.run(&updated, 11, DreamPolicy::manual()).await.unwrap();
    let current = f.note().await;
    assert_eq!(current.meta.path, scope.path);
    assert_eq!(rebuilt.note_id.as_ref(), Some(&current.meta.id));
    assert_ne!(current.meta.id, old);
    assert_eq!(current.meta.revision, 1);
    assert!(matches!(
        scope.publish(&f.store, stale.state, 12).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        f.store.delete_note(&f.memory, &old, 1).await,
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(f.note().await, current);
    assert!(f.values().await.is_empty());
}

#[tokio::test]
async fn a_manual_copy_at_the_expected_path_cannot_impersonate_the_old_snapshot() {
    let f = Fixture::new().await;
    let manual = DreamPolicy::manual();
    f.run(&[source(1, "remember: editor=vim")], 10, manual)
        .await
        .unwrap();
    let mut old = f.note().await;
    f.store
        .delete_note(&f.memory, &old.meta.id, 1)
        .await
        .unwrap();
    old.meta.id = MemoryNote::new_id();
    f.store.create_note(&f.memory, old.clone()).await.unwrap();
    assert!(matches!(
        f.run(&[source(2, "forget: editor")], 11, manual).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(f.note().await, old);
}

#[tokio::test]
async fn byte_and_item_limits_leave_a_resumable_cursor() {
    let f = Fixture::new().await;
    let manual = DreamPolicy::manual();
    let inputs: Vec<_> = (1..=17)
        .map(|seq| source(seq, &"a".repeat(MAX_MESSAGE)))
        .collect();
    let report = f.run(&inputs, 10, manual).await.unwrap();
    assert!(report.budget_exhausted);
    assert_eq!((report.processed, report.input_bytes), (16, MAX_BYTES));
    assert_eq!(f.cursor().await, Some(16));
    let inputs: Vec<_> = (17..=145).map(|seq| source(seq, "ok")).collect();
    let report = f.run(&inputs, 11, manual).await.unwrap();
    assert!(report.budget_exhausted);
    assert_eq!(report.processed, MAX_NEW);
    assert_eq!(f.cursor().await, Some(144));
    let report = f.run(&inputs, 12, manual).await.unwrap();
    assert!(!report.budget_exhausted);
    assert_eq!(report.processed, 1);
    assert_eq!(f.cursor().await, Some(145));
}
