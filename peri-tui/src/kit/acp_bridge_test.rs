use super::AcpEventData;
use super::AcpEventWithEpoch;

use super::BridgeState;
use super::CancellationToken;
use super::CurrentTurn;
use super::DeterministicClock;
use super::PUBLICATION_INTERVAL;
use super::PublicationIntent;
use super::PublicationObservation;
use super::PublicationReason;
use super::PublicationScheduler;
use super::SessionPhase;
use super::acp_events;
use super::atoms;
use super::mpsc;

use crate::kit::acp_types::PendingInteraction;

use serial_test::serial;

#[path = "acp_bridge_cancel_test.rs"]
mod cancel_tests;
#[path = "acp_bridge_test/window_test.rs"]
mod window_test;

pub(super) fn scheduler_state() -> BridgeState {
    crate::kit::atoms::init_atoms();
    BridgeState {
        child_runs: Default::default(),
        variant: 0,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase: SessionPhase::PromptRunning,
        popup_kind: None,
        generation: 0,
        active_session_id: "s1".into(),
        compact_just_completed: false,
        last_submitted_text: None,
        last_pushed_text_len: 0,
        last_pushed_reasoning_len: 0,
        last_successful_todos: None,
        todo_baseline_sequence: None,
        next_todo_sequence: 0,
        todo_call_inputs: Default::default(),
        turn_generation: 0,
        last_prompt_generation: 0,
        current_request_id: None,
        pending_cache_usage: None,
        cache_coverage_warned: false,
        publication_intent: Default::default(),
        folded_history: Default::default(),
        window: Default::default(),
    }
}

struct ReplayAtomsGuard {
    view: atoms::ViewModelsSnapshot,
    acp: atoms::AcpStateSnapshot,
    steers: crate::kit::steer_state::SteerState,
}

impl ReplayAtomsGuard {
    fn new() -> Self {
        crate::kit::atoms::init_atoms();
        Self {
            view: atoms::VIEW_MODELS.state().read().clone(),
            acp: atoms::ACP_STATE.state().read().clone(),
            steers: crate::kit::steer_state::STEERS.state().read().clone(),
        }
    }
}

impl Drop for ReplayAtomsGuard {
    fn drop(&mut self) {
        *atoms::VIEW_MODELS.state().write() = self.view.clone();
        *atoms::ACP_STATE.state().write() = self.acp.clone();
        *crate::kit::steer_state::STEERS.state().write() = self.steers.clone();
    }
}

/// [回归测试] 历史 assistant 只改 committed；旧 scheduler 只检查 current_turn，
/// 导致最后一个 user 之后的回答永远没有进入 VIEW_MODELS。
#[tokio::test]
#[serial]
async fn test_replay_persisted_history_publishes_final_assistant_in_order() {
    let _restore = ReplayAtomsGuard::new();
    use crate::acp_client::AcpNotification;
    use crate::kit::atoms::VIEW_MODELS;
    use crate::kit::tui_render_unit::TuiRenderUnit;
    use agent_client_protocol_schema::v2::UpdateSessionNotification;
    use peri_acp::dispatch::{ReplayError, ReplaySender, replay_persisted_session_history};
    use peri_acp_types::PeriCaps;
    use peri_acp_types::messages::BaseMessage;
    use peri_acp_types::messages::ContentBlock;
    use peri_acp_types::messages::MessageContent;
    use peri_acp_types::store::ThreadStore;
    use peri_acp_types::thread::ThreadMeta;
    use peri_resources::sessions::SqliteThreadStore;
    struct WireSender(mpsc::Sender<AcpNotification>);
    #[async_trait::async_trait]
    impl ReplaySender for WireSender {
        async fn send(&self, notif: UpdateSessionNotification) -> Result<(), ReplayError> {
            self.0
                .send(AcpNotification::SessionUpdate {
                    session_id: notif.session_id.to_string(),
                    params: serde_json::to_value(notif)
                        .expect("send: fixture must serialize to JSON"),
                })
                .await
                .expect("send: fixture must serialize to JSON");
            Ok(())
        }

        async fn send_system_reminder(
            &self,
            _session_id: &str,
            _reminder: &peri_acp_types::system_reminder::SystemReminder,
            _caps: &PeriCaps,
            _marks: &peri_acp::dispatch::EntryMarks<'_>,
        ) -> Result<(), ReplayError> {
            // 本 fixture 只走标准 SessionUpdate 通道（历史里没有 canonical reminder）。
            Ok(())
        }
    }
    let dir = tempfile::tempdir().expect("replay persisted history publishes final assistant in order: isolated fixture workspace must remain accessible");
    let path = dir.path().join("history.db");
    let cases = [
        vec![],
        vec![BaseMessage::human("未回答的问题")],
        vec![BaseMessage::ai("只有回答")],
        vec![BaseMessage::human("问题一"), BaseMessage::ai("回答一")],
        vec![
            BaseMessage::human("问题一"),
            BaseMessage::ai("回答一"),
            BaseMessage::human("问题二"),
            BaseMessage::ai(MessageContent::Blocks(vec![
                ContentBlock::Text {
                    text: "最后回答的前半段".into(),
                },
                ContentBlock::Text {
                    text: "最后回答的后半段".into(),
                },
            ])),
        ],
    ];
    for messages in cases {
        let expected: Vec<(bool, String)> = messages
            .iter()
            .flat_map(|message| {
                let content = match message {
                    BaseMessage::Human { content, .. } | BaseMessage::Ai { content, .. } => content,
                    _ => unreachable!(),
                };
                let parts = match content {
                    MessageContent::Text(text) => vec![text.clone()],
                    MessageContent::Blocks(blocks) => blocks
                        .iter()
                        .filter_map(|block| {
                            if let ContentBlock::Text { text } = block {
                                Some(text.clone())
                            } else {
                                None
                            }
                        })
                        .collect(),
                    _ => unreachable!(),
                };
                parts
                    .into_iter()
                    .map(|text| (matches!(message, BaseMessage::Human { .. }), text))
            })
            .collect();
        let store = SqliteThreadStore::try_new(&path).await.expect("replay persisted history publishes final assistant in order: fixture task and request must complete successfully");
        let id = store
            .create_thread(ThreadMeta::new_at(
                dir.path().to_str().expect("replay persisted history publishes final assistant in order: fixture paths and protocol text must be valid UTF-8"),
                peri_time::now_wall(),
            ))
            .await
            .expect("replay persisted history publishes final assistant in order: fixture task and request must complete successfully");
        store.append_messages(&id, &messages).await.expect("replay persisted history publishes final assistant in order: fixture task and request must complete successfully");
        drop(store);
        let reopened = SqliteThreadStore::try_new(&path).await.expect("replay persisted history publishes final assistant in order: fixture task and request must complete successfully");
        let payloads = reopened.load_context_payloads(&id).await.expect("replay persisted history publishes final assistant in order: fixture task and request must complete successfully");
        assert_eq!(payloads.len(), messages.len(), "磁盘重载不得按角色截断");
        let (notif_tx, notif_rx) =
            mpsc::channel(crate::acp_client::client::NOTIFICATION_QUEUE_CAPACITY);
        let (bridge_tx, mut bridge_rx) =
            mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
        let shutdown = CancellationToken::new();
        let notifier = crate::kit::acp_notifier::spawn_kit_notifier(
            notif_rx,
            crate::kit::acp_notifier::BridgeSink::direct(bridge_tx),
            shutdown.clone(),
        );
        // 本 fixture 演的是标准客户端（不协商分页）：回放不带条目位置戳。
        let generation = peri_acp::dispatch::LoadGeneration::from_client("tui-bridge-test");
        replay_persisted_session_history(
            &id,
            &payloads,
            &WireSender(notif_tx.clone()),
            &PeriCaps {
                replay: true,
                ..Default::default()
            },
            &peri_acp::dispatch::ReplayMarks::without_entry_marks(&generation, &id),
        )
        .await
        .expect("replay persisted history publishes final assistant in order: fixture task and request must complete successfully");
        let mut state = scheduler_state();
        state.phase = SessionPhase::Idle;
        state.active_session_id = id;
        *VIEW_MODELS.state().write() = Default::default();
        let mut scheduler = PublicationScheduler::default();
        let now = peri_time::Instant::now();
        for _ in &expected {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), bridge_rx.recv())
                .await
                .expect("回放通知应及时到达")
                .expect("replay persisted history publishes final assistant in order: fixture task and request must complete successfully");
            assert_eq!(event.active_session_id, state.active_session_id);
            let intent = acp_events::dispatch_for_bridge(&mut state, &event.event);
            scheduler.accept_at(intent, &mut state, now);
        }
        shutdown.cancel();
        notifier.await.expect("replay persisted history publishes final assistant in order: fixture task and request must complete successfully");
        assert!(
            state.current_turn.is_empty(),
            "回放不应依赖 live turn 的 dirty 标记"
        );
        assert!(!scheduler.fire_at(&mut state, now + PUBLICATION_INTERVAL / 2));
        scheduler.fire_at(&mut state, now + PUBLICATION_INTERVAL);
        let snapshot = VIEW_MODELS.state().read().clone();
        let actual: Vec<_> = snapshot
            .items
            .iter()
            .filter_map(|item| match item {
                TuiRenderUnit::TuiUserBubble(bubble) => Some((true, bubble.text.clone())),
                TuiRenderUnit::TuiAssistantBubble(bubble) => Some((false, bubble.text.clone())),
                TuiRenderUnit::TuiDivider(_) => None,
                other => panic!("非预期回放条目：{other:?}"),
            })
            .collect();
        assert_eq!(
            actual, expected,
            "恢复须按顺序发布全部内容，包括最后 assistant"
        );
        let generation = state.generation;
        assert!(!scheduler.fire_at(&mut state, now + PUBLICATION_INTERVAL * 2));
        assert_eq!(state.generation, generation, "完成后不得重复发布");
    }
}

/// [回归测试] channel 关闭发生在合帧 deadline 前时，committed 尾部也必须刷新。
#[test]
#[serial]
fn test_replay_receiver_close_publishes_committed_tail() {
    let _restore = ReplayAtomsGuard::new();
    use crate::kit::atoms::{BRIDGE_RESET_COUNTER, VIEW_MODELS};
    let mut state = scheduler_state();
    *VIEW_MODELS.state().write() = Default::default();
    let mut scheduler = PublicationScheduler::default();
    let intent = acp_events::dispatch_for_bridge(
        &mut state,
        &AcpEventData::CommittedAssistantText {
            text: "连接关闭前的最终回答".into(),
            reasoning: None,
            message_id: None,
        },
    );
    scheduler.accept(intent, &mut state);
    let mut last_reset = BRIDGE_RESET_COUNTER.get();
    super::flush_on_receiver_close(&mut state, &mut scheduler, &mut last_reset);
    assert_eq!(VIEW_MODELS.state().read().items.len(), 1);
    assert!(scheduler.pending_deadline.is_none());
}

/// [回归测试] 已发布工具卡的完成更新不改变 committed 长度，仍须发布新内容。
#[test]
#[serial]
fn test_replay_tool_completion_publishes_same_length_update() {
    let _restore = ReplayAtomsGuard::new();
    use crate::kit::atoms::VIEW_MODELS;
    use crate::kit::tui_render_unit::{TuiRenderUnit, flatten_units};
    let mut state = scheduler_state();
    let mut scheduler = PublicationScheduler::default();
    let now = peri_time::Instant::now();
    let intent = acp_events::dispatch_for_bridge(
        &mut state,
        &AcpEventData::ReplayToolStarted {
            tool_id: "tool".into(),
            tool_name: "Read".into(),
            input_summary: "合成文件".into(),
            raw_input: serde_json::json!({}),
        },
    );
    scheduler.accept_at(intent, &mut state, now);
    assert!(scheduler.fire_at(&mut state, now + PUBLICATION_INTERVAL));
    let intent = acp_events::dispatch_for_bridge(
        &mut state,
        &AcpEventData::ReplayToolEnded {
            tool_id: "tool".into(),
            output_summary: "合成失败结果".into(),
            is_error: true,
        },
    );
    scheduler.accept_at(intent, &mut state, now + PUBLICATION_INTERVAL);
    assert!(scheduler.fire_at(&mut state, now + PUBLICATION_INTERVAL * 2));
    let snapshot = VIEW_MODELS.state().read().clone();
    assert_eq!(snapshot.items.len(), 1);
    let card = flatten_units(&snapshot.items)
        .into_iter()
        .find_map(|vm| match vm {
            TuiRenderUnit::TuiToolCard(card) => Some(card),
            _ => None,
        })
        .expect("应保留工具卡");
    assert!(!card.is_running);
    assert!(card.is_error);
    assert_eq!(card.output_summary, "合成失败结果");
}

#[test]
#[serial]
fn test_production_scheduler_uses_fixed_deadline_and_terminal_invalidates_it() {
    use crate::kit::atoms::VIEW_MODELS;

    *VIEW_MODELS.state().write() = Default::default();
    let mut state = scheduler_state();
    let mut scheduler = PublicationScheduler::default();

    state.current_turn.append_text("first", Some("m1"));
    scheduler.accept(PublicationIntent::Immediate, &mut state);
    assert_eq!(state.generation, 1);

    let now = peri_time::Instant::now();
    state.current_turn.append_text(" second", Some("m1"));
    scheduler.accept_at(PublicationIntent::Deferred, &mut state, now);
    let fixed_deadline = scheduler.pending_deadline.expect("deadline scheduled");
    state.current_turn.append_text(" third", Some("m1"));
    scheduler.accept_at(
        PublicationIntent::Deferred,
        &mut state,
        now + std::time::Duration::from_millis(25),
    );
    assert_eq!(scheduler.pending_deadline, Some(fixed_deadline));

    assert!(!scheduler.fire_at(&mut state, now + std::time::Duration::from_millis(49)));
    assert_eq!(state.generation, 1);
    assert!(scheduler.fire_at(&mut state, fixed_deadline));
    assert_eq!(state.generation, 2);
    assert_eq!(state.current_turn.text, "first second third");

    state.current_turn.append_text(" final", Some("m1"));
    scheduler.accept(PublicationIntent::Deferred, &mut state);
    scheduler.accept(PublicationIntent::Immediate, &mut state);
    assert!(scheduler.pending_deadline.is_none());
    let terminal_generation = state.generation;
    assert_eq!(state.generation, terminal_generation);
}

#[test]
#[serial]
fn test_production_scheduler_lifecycle_invalidation_matrix_is_stale_noop() {
    use crate::kit::atoms::VIEW_MODELS;

    for lifecycle in ["terminal", "reset", "session", "shutdown"] {
        *VIEW_MODELS.state().write() = Default::default();
        let mut state = scheduler_state();
        state.current_turn.append_text("pending", Some("m1"));
        let mut scheduler = PublicationScheduler::default();
        let now = peri_time::Instant::now();
        scheduler.accept_at(PublicationIntent::Deferred, &mut state, now);
        let stale_deadline = scheduler.pending_deadline.expect("production scheduler lifecycle invalidation matrix is stale noop: the fixture establishes scheduler.pending_deadline before this assertion");

        match lifecycle {
            "terminal" => scheduler.accept_at(PublicationIntent::Immediate, &mut state, now),
            "reset" | "session" | "shutdown" => scheduler.invalidate(),
            _ => unreachable!(),
        }
        let generation = state.generation;
        assert!(!scheduler.fire_at(&mut state, stale_deadline));
        assert_eq!(state.generation, generation, "lifecycle={lifecycle}");
    }
}

#[test]
#[serial]
fn test_receiver_close_reset_wins_over_dirty_final_publication() {
    use crate::kit::atoms::{ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, VIEW_MODELS};

    let old_reset = BRIDGE_RESET_COUNTER.get();
    *ACTIVE_SESSION_ID.state().write() = "s2".into();
    *VIEW_MODELS.state().write() = Default::default();
    let mut state = scheduler_state();
    state.current_turn.append_text("stale", Some("m1"));
    let mut last_reset = old_reset;
    let new_reset = old_reset.wrapping_add(1);
    BRIDGE_RESET_COUNTER.set(new_reset);

    let mut scheduler = PublicationScheduler::default();
    scheduler.accept_at(
        PublicationIntent::Deferred,
        &mut state,
        peri_time::Instant::now(),
    );
    super::flush_on_receiver_close(&mut state, &mut scheduler, &mut last_reset);

    assert!(scheduler.pending_deadline.is_none());
    assert_eq!(state.active_session_id, "s2");
    assert!(VIEW_MODELS.state().read().items.is_empty());
    BRIDGE_RESET_COUNTER.set(old_reset);
}

/// [回归测试] reset 被 tick 先观察时，manual compact 的 UI-only 完成提示仍
/// 必须进入同一 session 的 replay 快照。
#[test]
#[serial]
fn test_bridge_reset_rehydrates_pending_compact_note_for_same_session() {
    use crate::kit::atoms::{
        ACP_STATE, ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, FOCUSED_ENTRY, FOLD_OVERRIDES,
        INPUT_BUFFER, PENDING_COMPACT_NOTE, VIEW_MODELS,
    };
    use crate::kit::tui_render_unit::TuiRenderUnit;

    let old_active = ACTIVE_SESSION_ID.state().read().clone();
    let old_note = PENDING_COMPACT_NOTE.state().read().clone();
    let old_reset = BRIDGE_RESET_COUNTER.get();
    let old_acp_state = ACP_STATE.state().read().clone();
    let old_input = INPUT_BUFFER.state().read().clone();
    let old_fold_overrides = FOLD_OVERRIDES.state().read().clone();
    let old_focused_entry = FOCUSED_ENTRY.state().read().clone();
    let old_view = VIEW_MODELS.state().read().clone();
    *ACTIVE_SESSION_ID.state().write() = "s1".into();
    PENDING_COMPACT_NOTE.set(Some("compact complete".into()));
    let mut state = scheduler_state();
    let mut last_reset = old_reset;

    super::apply_bridge_reset(&mut state, &mut last_reset, old_reset.wrapping_add(1));

    assert!(matches!(
        state.current_turn.view_models().iter().next(),
        Some(TuiRenderUnit::TuiSystemNote(note)) if note.text == "compact complete"
    ));
    assert!(PENDING_COMPACT_NOTE.state().read().is_none());
    assert!(!crate::kit::atoms::ACP_STATE.state().read().is_loading);

    *ACTIVE_SESSION_ID.state().write() = old_active;
    *PENDING_COMPACT_NOTE.state().write() = old_note;
    BRIDGE_RESET_COUNTER.set(old_reset);
    *ACP_STATE.state().write() = old_acp_state;
    *INPUT_BUFFER.state().write() = old_input;
    *FOLD_OVERRIDES.state().write() = old_fold_overrides;
    *FOCUSED_ENTRY.state().write() = old_focused_entry;
    *VIEW_MODELS.state().write() = old_view;
}

/// 普通 thread 切换不能把旧 session 的 compact 完成提示带到新 session。
#[test]
#[serial]
fn test_bridge_reset_discards_pending_compact_note_on_session_switch() {
    use crate::kit::atoms::{
        ACP_STATE, ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, FOCUSED_ENTRY, FOLD_OVERRIDES,
        INPUT_BUFFER, PENDING_COMPACT_NOTE, VIEW_MODELS,
    };

    let old_active = ACTIVE_SESSION_ID.state().read().clone();
    let old_note = PENDING_COMPACT_NOTE.state().read().clone();
    let old_reset = BRIDGE_RESET_COUNTER.get();
    let old_acp_state = ACP_STATE.state().read().clone();
    let old_input = INPUT_BUFFER.state().read().clone();
    let old_fold_overrides = FOLD_OVERRIDES.state().read().clone();
    let old_focused_entry = FOCUSED_ENTRY.state().read().clone();
    let old_view = VIEW_MODELS.state().read().clone();
    *ACTIVE_SESSION_ID.state().write() = "s2".into();
    PENDING_COMPACT_NOTE.set(Some("old compact complete".into()));
    let mut state = scheduler_state();
    let mut last_reset = old_reset;

    super::apply_bridge_reset(&mut state, &mut last_reset, old_reset.wrapping_add(1));

    assert!(state.current_turn.view_models().is_empty());
    assert!(PENDING_COMPACT_NOTE.state().read().is_none());

    *ACTIVE_SESSION_ID.state().write() = old_active;
    *PENDING_COMPACT_NOTE.state().write() = old_note;
    BRIDGE_RESET_COUNTER.set(old_reset);
    *ACP_STATE.state().write() = old_acp_state;
    *INPUT_BUFFER.state().write() = old_input;
    *FOLD_OVERRIDES.state().write() = old_fold_overrides;
    *FOCUSED_ENTRY.state().write() = old_focused_entry;
    *VIEW_MODELS.state().write() = old_view;
}

/// replay 的 user/assistant 事件是历史投影，不能重新把 reset 后的 bridge
/// 置回 loading；终态应由 reset 的 Idle 保持。
#[test]
#[serial]
fn test_compact_replay_events_keep_bridge_idle_after_reset() {
    use crate::kit::atoms::{
        ACP_STATE, ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, FOCUSED_ENTRY, FOLD_OVERRIDES,
        INPUT_BUFFER, PENDING_COMPACT_NOTE, VIEW_MODELS,
    };

    let old_active = ACTIVE_SESSION_ID.state().read().clone();
    let old_note = PENDING_COMPACT_NOTE.state().read().clone();
    let old_reset = BRIDGE_RESET_COUNTER.get();
    let old_acp_state = ACP_STATE.state().read().clone();
    let old_input = INPUT_BUFFER.state().read().clone();
    let old_fold_overrides = FOLD_OVERRIDES.state().read().clone();
    let old_focused_entry = FOCUSED_ENTRY.state().read().clone();
    let old_view = VIEW_MODELS.state().read().clone();
    *ACTIVE_SESSION_ID.state().write() = "s1".into();
    let mut state = scheduler_state();
    let mut last_reset = old_reset;
    super::apply_bridge_reset(&mut state, &mut last_reset, old_reset.wrapping_add(1));

    acp_events::dispatch_for_bridge(
        &mut state,
        &AcpEventData::ReplayedUserBubble {
            input_id: "replay-user".into(),
            text: "old prompt".into(),
        },
    );
    acp_events::dispatch_for_bridge(
        &mut state,
        &AcpEventData::CommittedAssistantText {
            text: "old answer".into(),
            reasoning: None,
            message_id: None,
        },
    );

    assert_eq!(state.phase, SessionPhase::Idle);
    assert!(!crate::kit::atoms::ACP_STATE.state().read().is_loading);

    *ACTIVE_SESSION_ID.state().write() = old_active;
    *PENDING_COMPACT_NOTE.state().write() = old_note;
    BRIDGE_RESET_COUNTER.set(old_reset);
    *ACP_STATE.state().write() = old_acp_state;
    *INPUT_BUFFER.state().write() = old_input;
    *FOLD_OVERRIDES.state().write() = old_fold_overrides;
    *FOCUSED_ENTRY.state().write() = old_focused_entry;
    *VIEW_MODELS.state().write() = old_view;
}

#[test]
fn test_deterministic_clock_advances_without_sleep() {
    let mut clock = DeterministicClock::default();
    clock.advance_ms(50);
    assert_eq!(clock.now_ms(), 50);
}

#[test]
fn test_publication_observer_records_metadata_without_content() {
    super::reset_perf_counters();
    let observations = [
        PublicationObservation {
            generation: 7,
            source_version: 11,
            reason: PublicationReason::Intermediate,
        },
        PublicationObservation {
            generation: 8,
            source_version: 12,
            reason: PublicationReason::Terminal,
        },
        PublicationObservation {
            generation: 0,
            source_version: 13,
            reason: PublicationReason::Reset,
        },
    ];
    for observation in observations {
        super::observe_publication(observation);
    }
    let counters = super::perf_counters();
    assert_eq!(
        (
            observations,
            counters.intermediate_publications,
            counters.terminal_publications,
            counters.reset_publications,
        ),
        (observations, 1, 1, 1)
    );
}

fn hitl() -> AcpEventData {
    AcpEventData::HitlPending(PendingInteraction {
        owner: Default::default(),
        request_id_json: "\"h\"".into(),
        payload: HitlPending {
            tool_name: "Bash".into(),
            tool_input: serde_json::Value::Null,
            batch: None,
        },
    })
}

fn ask_user() -> AcpEventData {
    AcpEventData::AskUser(PendingInteraction {
        owner: Default::default(),
        request_id_json: "\"a\"".into(),
        payload: AskUser {
            questions: vec![],
            elicitation: None,
        },
    })
}

/// [回归测试] 入站 interaction 只接受非空且精确匹配的 active session。
#[test]
fn test_interaction_gate_requires_nonempty_exact_active_session() {
    for event in [hitl(), ask_user()] {
        assert!(super::accepts_event_session(&event, "s1", "s1", false));
        assert!(!super::accepts_event_session(&event, "", "s1", false));
        assert!(!super::accepts_event_session(&event, "s1", "", false));
        assert!(!super::accepts_event_session(&event, "s1", "s2", false));
        assert!(super::accepts_event_session(&event, "s1", "s1", true));
    }
}

#[test]
fn test_ordinary_gate_preserves_nonreset_wildcards() {
    let event = AcpEventData::InteractionTerminal {
        owner: Default::default(),
        outcome: crate::acp_client::InteractionUiOutcome::Resolved {
            result: "done".into(),
        },
    };
    assert!(super::accepts_event_session(&event, "", "s1", false));
    assert!(super::accepts_event_session(&event, "s1", "", false));
    assert!(super::accepts_event_session(&event, "s1", "s1", false));
    assert!(!super::accepts_event_session(&event, "s1", "s2", false));
}

#[test]
fn test_ordinary_gate_preserves_just_reset_rules() {
    let event = AcpEventData::PromptStarted;
    assert!(super::accepts_event_session(&event, "s1", "", true));
    assert!(super::accepts_event_session(&event, "s1", "s1", true));
    assert!(!super::accepts_event_session(&event, "", "s1", true));
    assert!(!super::accepts_event_session(&event, "s1", "s2", true));
}

fn goal_snapshot(objective: &str, continuation_count: u64) -> AcpEventData {
    AcpEventData::GoalSnapshot {
        objective: Some(objective.into()),
        status: Some(peri_acp_types::goal::GoalStatus::Active),
        token_budget: None,
        tokens_used: 0,
        time_used_seconds: 0,
        continuation_count,
        blocked_reason: None,
    }
}

/// Goal 投影必须服从普通事件的 session ownership gate。
#[tokio::test]
#[serial]
async fn test_goal_snapshot_bridge_accepts_current_session_and_drops_stale_session() {
    use crate::kit::atoms::{ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, GOAL_SNAPSHOT};

    let old_active = ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = BRIDGE_RESET_COUNTER.get();
    let old_goal = GOAL_SNAPSHOT.state().read().clone();
    *ACTIVE_SESSION_ID.state().write() = "s1".into();
    *GOAL_SNAPSHOT.state().write() = None;
    BRIDGE_RESET_COUNTER.set(old_reset.wrapping_add(1));

    let (tx, rx) = mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
    let (observed_tx, mut observed_rx) = mpsc::unbounded_channel();
    let shutdown = CancellationToken::new();
    let handle = super::spawn_acp_bridge_observed(rx, shutdown.clone(), observed_tx);

    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: goal_snapshot("current", 2),
        active_session_id: "s1".into(),
    })
    .await
    .expect("goal snapshot bridge accepts current session and drops stale session: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(true));
    assert_eq!(
        GOAL_SNAPSHOT
            .state()
            .read()
            .as_ref()
            .and_then(|goal| goal.objective.as_deref()),
        Some("current")
    );

    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: goal_snapshot("stale", 99),
        active_session_id: "s0".into(),
    })
    .await
    .expect("goal snapshot bridge accepts current session and drops stale session: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(false));
    let projected = GOAL_SNAPSHOT.state().read().clone().expect("goal snapshot bridge accepts current session and drops stale session: isolated fixture workspace must remain accessible");
    assert_eq!(projected.objective.as_deref(), Some("current"));
    assert_eq!(projected.continuation_count, 2);

    shutdown.cancel();
    drop(tx);
    handle.await.expect("goal snapshot bridge accepts current session and drops stale session: fixture task and request must complete successfully");
    *ACTIVE_SESSION_ID.state().write() = old_active;
    BRIDGE_RESET_COUNTER.set(old_reset);
    *GOAL_SNAPSHOT.state().write() = old_goal;
}

/// [回归测试] 会话切换后 A 的 prompt 错误不能清除 B 的 loading。
#[tokio::test]
#[serial]
async fn test_late_prompt_failure_from_previous_session_does_not_reset_loading() {
    use crate::kit::atoms::{ACP_STATE, ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER};
    let _restore = ReplayAtomsGuard::new();
    let old_active = ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = BRIDGE_RESET_COUNTER.get();
    *ACTIVE_SESSION_ID.state().write() = "s2".into();
    BRIDGE_RESET_COUNTER.set(old_reset.wrapping_add(1));
    let (tx, rx) = mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
    let (observed_tx, mut observed_rx) = mpsc::unbounded_channel();
    let shutdown = CancellationToken::new();
    let handle = super::spawn_acp_bridge_observed(rx, shutdown.clone(), observed_tx);
    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: AcpEventData::PromptSubmitted {
            request_id: Some("B".into()),
        },
        active_session_id: "s2".into(),
    })
    .await
    .expect("late prompt failure from previous session does not reset loading: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(true));
    assert!(ACP_STATE.state().read().is_loading);
    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: AcpEventData::PromptFailed {
            request_id: "A".into(),
        },
        active_session_id: "s1".into(),
    })
    .await
    .expect("late prompt failure from previous session does not reset loading: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(false));
    assert!(ACP_STATE.state().read().is_loading);
    shutdown.cancel();
    drop(tx);
    handle.await.expect("late prompt failure from previous session does not reset loading: fixture task and request must complete successfully");
    *ACTIVE_SESSION_ID.state().write() = old_active;
    BRIDGE_RESET_COUNTER.set(old_reset);
}

/// [回归测试] production bridge 在 session gate 前不发布 HITL UI state。
#[tokio::test]
#[serial]
async fn test_hitl_bridge_drops_unowned_events_before_all_side_effects() {
    use crate::kit::atoms::{
        ACP_STATE, ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, FOCUSED_ENTRY, FOLD_OVERRIDES,
        HITL_PENDING, INPUT_BUFFER, PENDING_COMPACT_NOTE, POPUP_KIND, PopupKind, VIEW_MODELS,
    };
    let old_acp_state = ACP_STATE.state().read().clone();
    let old_active = ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = BRIDGE_RESET_COUNTER.get();
    let old_input = INPUT_BUFFER.state().read().clone();
    let old_fold_overrides = FOLD_OVERRIDES.state().read().clone();
    let old_focused_entry = FOCUSED_ENTRY.state().read().clone();
    let old_compact_note = PENDING_COMPACT_NOTE.state().read().clone();
    let old_pending = HITL_PENDING.state().read().clone();
    let old_popup = *POPUP_KIND.state().read();
    let old_view = VIEW_MODELS.state().read().clone();
    *ACTIVE_SESSION_ID.state().write() = String::new();
    BRIDGE_RESET_COUNTER.set(old_reset.wrapping_add(1));
    let (tx, rx) = mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
    let (observed_tx, mut observed_rx) = mpsc::unbounded_channel();
    let shutdown = CancellationToken::new();
    let handle = super::spawn_acp_bridge_observed(rx, shutdown.clone(), observed_tx);
    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: AcpEventData::PromptStarted,
        active_session_id: String::new(),
    })
    .await
    .expect("hitl bridge drops unowned events before all side effects: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(true));
    *HITL_PENDING.state().write() = Some(PendingInteraction {
        owner: Default::default(),
        request_id_json: "\"sentinel\"".into(),
        payload: HitlPending {
            tool_name: "sentinel".into(),
            tool_input: serde_json::Value::Null,
            batch: None,
        },
    });
    *POPUP_KIND.state().write() = Some(PopupKind::OAuth);
    let sentinel_view = VIEW_MODELS.state().read().clone();
    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: hitl(),
        active_session_id: "s1".into(),
    })
    .await
    .expect("hitl bridge drops unowned events before all side effects: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(false));
    assert_eq!(
        HITL_PENDING
            .state()
            .read()
            .as_ref()
            .expect("hitl bridge drops unowned events before all side effects: the fixture storage and layout must support the requested operation")
            .request_id_json,
        "\"sentinel\""
    );
    assert_eq!(*POPUP_KIND.state().read(), Some(PopupKind::OAuth));
    assert_eq!(
        VIEW_MODELS.state().read().items.len(),
        sentinel_view.items.len()
    );
    *ACTIVE_SESSION_ID.state().write() = "s1".into();
    BRIDGE_RESET_COUNTER.set(old_reset.wrapping_add(2));
    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: AcpEventData::PromptStarted,
        active_session_id: "s1".into(),
    })
    .await
    .expect("hitl bridge drops unowned events before all side effects: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(true));
    *HITL_PENDING.state().write() = Some(PendingInteraction {
        owner: Default::default(),
        request_id_json: "\"sentinel\"".into(),
        payload: HitlPending {
            tool_name: "sentinel".into(),
            tool_input: serde_json::Value::Null,
            batch: None,
        },
    });
    *POPUP_KIND.state().write() = Some(PopupKind::OAuth);
    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: hitl(),
        active_session_id: "stale".into(),
    })
    .await
    .expect("hitl bridge drops unowned events before all side effects: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(false));
    assert_eq!(
        HITL_PENDING
            .state()
            .read()
            .as_ref()
            .expect("hitl bridge drops unowned events before all side effects: the fixture storage and layout must support the requested operation")
            .request_id_json,
        "\"sentinel\""
    );
    assert_eq!(*POPUP_KIND.state().read(), Some(PopupKind::OAuth));
    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: hitl(),
        active_session_id: "s1".into(),
    })
    .await
    .expect("hitl bridge drops unowned events before all side effects: fixture task and request must complete successfully");
    assert_eq!(observed_rx.recv().await, Some(true));
    assert_eq!(
        HITL_PENDING
            .state()
            .read()
            .as_ref()
            .expect("hitl bridge drops unowned events before all side effects: the fixture storage and layout must support the requested operation")
            .request_id_json,
        "\"h\""
    );
    assert_eq!(*POPUP_KIND.state().read(), Some(PopupKind::Hitl));
    assert!(VIEW_MODELS.state().read().items.iter().any(|vm| matches!(vm, crate::kit::tui_render_unit::TuiRenderUnit::TuiAskUserBlock(block) if block.request_id.as_deref() == Some("\"h\""))));
    shutdown.cancel();
    drop(tx);
    handle.await.expect("hitl bridge drops unowned events before all side effects: fixture task and request must complete successfully");
    *ACP_STATE.state().write() = old_acp_state;
    *ACTIVE_SESSION_ID.state().write() = old_active;
    BRIDGE_RESET_COUNTER.set(old_reset);
    *INPUT_BUFFER.state().write() = old_input;
    *FOLD_OVERRIDES.state().write() = old_fold_overrides;
    *FOCUSED_ENTRY.state().write() = old_focused_entry;
    *PENDING_COMPACT_NOTE.state().write() = old_compact_note;
    *HITL_PENDING.state().write() = old_pending;
    *POPUP_KIND.state().write() = old_popup;
    *VIEW_MODELS.state().write() = old_view;
}

#[test]
fn test_compact_lifecycle_events_are_scoped_to_active_session() {
    let scheduled = AcpEventData::CompactScheduled {
        strategy: "async".into(),
    };
    let ended = AcpEventData::CompactEnded {
        strategy: "async".into(),
        outcome: "failed".into(),
    };
    for event in [&scheduled, &ended] {
        assert!(super::accepts_event_session(event, "s1", "s1", false));
        assert!(!super::accepts_event_session(event, "s1", "s2", false));
        assert!(!super::accepts_event_session(event, "s1", "s2", true));
    }
}

#[path = "acp_bridge_ask_user_test.rs"]
mod ask_user_tests;

#[path = "acp_bridge_child_origin_test.rs"]
mod child_origin_tests;

use peri_acp_types::event_data::AskUser;

use peri_acp_types::event_data::HitlPending;

use super::{apply_bridge_reset, spawn_acp_bridge_observed};

/// Bridge 任务运行在 tokio worker 线程上，必须按已发布的 UI locale 翻译
/// 压缩中行与完成提示，而不是落回线程默认英文。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn test_compact_notes_follow_ui_locale_on_bridge_task() {
    use crate::kit::atoms::{
        ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, CONTEXT_USAGE, ContextUsage, VIEW_MODELS,
    };
    use crate::kit::tui_render_unit::TuiRenderUnit;

    let _restore = ReplayAtomsGuard::new();
    struct Guard {
        active: String,
        reset: u64,
        usage: Option<ContextUsage>,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            *ACTIVE_SESSION_ID.state().write() = self.active.clone();
            BRIDGE_RESET_COUNTER.set(self.reset);
            *CONTEXT_USAGE.state().write() = self.usage;
            crate::i18n::init(Some("en"));
            crate::i18n::bind_ui_language();
        }
    }
    let _guard = Guard {
        active: ACTIVE_SESSION_ID.state().read().clone(),
        reset: BRIDGE_RESET_COUNTER.get(),
        usage: *CONTEXT_USAGE.state().read(),
    };

    crate::i18n::init(Some("zh-CN"));
    crate::i18n::bind_ui_language();
    *ACTIVE_SESSION_ID.state().write() = "s1".into();
    BRIDGE_RESET_COUNTER.set(BRIDGE_RESET_COUNTER.get().wrapping_add(1));
    *VIEW_MODELS.state().write() = Default::default();
    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known {
        tokens: 184_000,
        window: 200_000,
    });

    let (tx, rx) = mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
    let (observed_tx, mut observed_rx) = mpsc::unbounded_channel();
    let shutdown = CancellationToken::new();
    let handle = spawn_acp_bridge_observed(rx, shutdown.clone(), observed_tx);
    let epoch = BRIDGE_RESET_COUNTER.get();

    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: epoch,
        event: AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
        active_session_id: "s1".into(),
    })
    .await
    .expect("send compact scheduled");
    assert_eq!(observed_rx.recv().await, Some(true));
    let note_texts = |view: &crate::kit::atoms::ViewModelsSnapshot| -> Vec<String> {
        view.items
            .iter()
            .filter_map(|unit| match unit {
                TuiRenderUnit::TuiSystemNote(note) => Some(note.text.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        note_texts(&VIEW_MODELS.state().read()),
        vec!["压缩上下文…".to_string()],
        "压缩中行应使用中文 UI 文案"
    );

    tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: epoch,
        event: AcpEventData::CompactCompleted {
            summary: String::new(),
            messages: Vec::new(),
            trigger: "auto".into(),
            strategy: "async".into(),
            affected_count: 141,
            estimated_tokens_saved: 118_869,
            estimated_tokens_after: 68_859,
            files: Vec::new(),
            skills: Vec::new(),
        },
        active_session_id: "s1".into(),
    })
    .await
    .expect("send compact completed");
    assert_eq!(observed_rx.recv().await, Some(true));
    let notes = note_texts(&VIEW_MODELS.state().read());
    assert_eq!(notes.len(), 1, "完成提示应替换压缩中行: {notes:?}");
    assert!(notes[0].contains("异步压缩完成"), "{}", notes[0]);
    assert!(
        notes[0].contains("上下文占用 94% → 34%"),
        "压缩前百分比应取事件估算而非陈旧状态栏快照: {}",
        notes[0]
    );
    assert!(
        !notes[0].contains("92%") && !notes[0].contains("Skills"),
        "不得回退陈旧百分比或混入英文 Skills: {}",
        notes[0]
    );

    shutdown.cancel();
    drop(tx);
    handle.await.expect("bridge task should stop");
}
