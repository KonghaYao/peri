use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Wake, Waker};

use super::*;
use crate::domain::{ItemOrder, SessionsWindow, TurnsWindow};
use crate::store::{
    InputPut, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage, SwarmItemRow,
    SwarmSessionPatch, SwarmSessionUpdate, SwarmTurnRow, SwarmTurnUsageRow,
};

struct CheckCloseExclusion {
    log: Arc<ItemLog>,
    locked_during_send: AtomicBool,
}

impl Wake for CheckCloseExclusion {
    fn wake(self: Arc<Self>) {
        // broadcast 同步唤醒订阅者；在发送点检查关闭方能否取走 stream。
        self.locked_during_send
            .store(self.log.state.try_lock().is_none(), Ordering::Relaxed);
    }
}

#[tokio::test]
async fn first_live_send_excludes_the_terminal_and_introduces_the_item_once() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    let probe = Arc::new(CheckCloseExclusion {
        log: Arc::clone(&log),
        locked_during_send: AtomicBool::new(false),
    });
    {
        let waker = Waker::from(Arc::clone(&probe));
        let mut recv = std::pin::pin!(events.recv());
        assert!(recv
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending());
        log.ingest("session/update", &chunk("hi")).await;
        assert!(probe.locked_during_send.load(Ordering::Relaxed));
    }
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let frames = official_types(&drain(&mut events));
    assert_eq!(
        &frames[..3],
        [
            "agent.session.turn.item.added",
            "agent.session.turn.content_part.added",
            "agent.session.turn.output_text.delta",
        ]
    );
    assert_eq!(
        frames
            .iter()
            .filter(|&&kind| kind == "agent.session.turn.item.added")
            .count(),
        1
    );
    assert!(frames[3..].contains(&"agent.session.turn.item.done"));
}

#[tokio::test]
async fn completion_introduces_an_item_whose_live_send_had_no_receivers() {
    let Fixture { log, events, .. } = fixture().await;
    drop(events);
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest("session/update", &chunk("hi")).await;
    let mut events = log.channel.subscribe();
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let frames = official_types(&drain(&mut events));
    assert_eq!(
        &frames[..2],
        [
            "agent.session.turn.item.added",
            "agent.session.turn.content_part.added",
        ]
    );
    assert!(frames[2..].contains(&"agent.session.turn.item.done"));
}

/// [回归测试] 终态 upsert 失败时，不能向客户端广播未落库的完成状态（#702）。
#[tokio::test(start_paused = true)]
async fn test_terminal_upsert_failure_suppresses_completed() {
    assert_terminal_upsert_failure(TurnOutcome::Completed("end_turn".into())).await;
}

/// [回归测试] ACP 执行失败也不能绕过终态写入（#702）。
#[tokio::test(start_paused = true)]
async fn test_terminal_upsert_failure_suppresses_failed() {
    assert_terminal_upsert_failure(TurnOutcome::Failed {
        code: -32603,
        message: "执行失败".into(),
    })
    .await;
}

async fn assert_terminal_upsert_failure(outcome: TurnOutcome) {
    let store: Arc<dyn SwarmStore> = Arc::new(OutputStore::new(Fault::TerminalUpsert));
    store.swarm_upsert_session(session_row()).await.unwrap();
    let (channel, mut events) = broadcast::channel(64);
    let log = ItemLog::new("agent-1", Arc::clone(&store), channel, Arc::default());
    log.begin_turn("req-1", "turn_1").await.unwrap();
    drain(&mut events);
    log.finish_turn("req-1", outcome).await;
    let published = drain(&mut events);
    assert!(
        published.is_empty(),
        "终态未落库，不应广播 turn 或 session 终态：{published:?}"
    );
    let turn = crate::service::get_turn_from_store(store.as_ref(), "agent-1", "turn_1")
        .await
        .unwrap();
    assert_eq!(turn.status, "in_progress");
    assert_eq!(turn.completed_at, None);
    let session = store.swarm_get_session("agent-1").await.unwrap().unwrap();
    assert_eq!(session.state, SessionState::Running);
    assert!(!log.has_open_turn(), "应释放本次执行的内存状态");
}

#[tokio::test(start_paused = true)]
async fn test_published_terminal_matches_turn_retrieve() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.unwrap();
    let opening = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .unwrap()
        .unwrap();
    let usage = json!({ "input_tokens": 10, "output_tokens": 3 });
    // 终态没有新的 usage 时，存储会保留此前写入的值。
    store
        .swarm_record_turn_usage(
            "agent-1",
            "turn_1",
            opening.created_at,
            opening.started_at,
            &usage,
        )
        .await
        .unwrap();
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let published = drain(&mut events)
        .into_iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnCompleted { turn, .. }) => Some(turn),
            _ => None,
        })
        .expect("应发布已落库的完成终态");
    let retrieved = crate::service::get_turn_from_store(store.as_ref(), "agent-1", "turn_1")
        .await
        .unwrap();
    assert_eq!(retrieved.status, "completed");
    assert_eq!(retrieved.usage, Some(usage));
    assert_eq!(published, retrieved);
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Fault {
    TerminalUpsert,
    RejectFirst,
    LoseReply,
    LoseRetryReply,
    DifferentText,
    Unreadable,
}

struct OutputStore {
    inner: MemorySwarmStore,
    fault: Fault,
    writes: parking_lot::Mutex<Vec<Vec<SwarmItemRow>>>,
}

impl OutputStore {
    fn new(fault: Fault) -> Self {
        Self {
            inner: MemorySwarmStore::new(),
            fault,
            writes: Default::default(),
        }
    }

    async fn write_output(
        &self,
        rows: &[SwarmItemRow],
        progress: Option<SwarmSessionUpdate>,
    ) -> Result<(), StoreError> {
        let attempt = {
            let mut writes = self.writes.lock();
            writes.push(rows.to_vec());
            writes.len()
        };
        match (self.fault, attempt) {
            (Fault::RejectFirst | Fault::LoseRetryReply, 1) => {
                return Err(StoreError::Unavailable("injected rejection".into()));
            }
            (Fault::DifferentText, 1) => {
                let mut altered = rows.to_vec();
                altered.last_mut().unwrap().payload["text"] = json!("different");
                self.inner.swarm_append_items(&altered, progress).await?;
            }
            (Fault::LoseReply | Fault::Unreadable, 1) | (Fault::LoseRetryReply, 2) => {
                self.inner.swarm_append_items(rows, progress).await?;
            }
            _ => return self.inner.swarm_append_items(rows, progress).await,
        }
        Err(StoreError::Unavailable("injected lost COMMIT reply".into()))
    }
}

#[tokio::test]
async fn transient_completion_failure_redelivers_only_the_original_report() {
    assert_report_delivery(Fault::RejectFirst, 2, true).await;
}

#[tokio::test]
async fn lost_completion_reply_confirms_the_full_batch_without_a_second_append() {
    assert_report_delivery(Fault::LoseReply, 1, true).await;
}

#[tokio::test]
async fn lost_redelivery_reply_confirms_the_same_report_once() {
    assert_report_delivery(Fault::LoseRetryReply, 2, true).await;
}

#[tokio::test]
async fn matching_item_ids_with_different_report_text_cannot_confirm_delivery() {
    assert_report_delivery(Fault::DifferentText, 1, false).await;
}

#[tokio::test]
async fn unreadable_delivery_evidence_neither_retries_nor_announces_completion() {
    assert_report_delivery(Fault::Unreadable, 1, false).await;
}

async fn assert_report_delivery(fault: Fault, expected_writes: usize, confirmed: bool) {
    let store = Arc::new(OutputStore::new(fault));
    store.swarm_upsert_session(session_row()).await.unwrap();
    let (channel, mut events) = broadcast::channel(64);
    let log = ItemLog::new("agent-1", store.clone(), channel, Arc::default());
    log.begin_turn("req-1", "turn_1").await.unwrap();
    log.ingest("session/update", &chunk_for("status", "test finished"))
        .await;
    log.ingest("session/update", &chunk("tests: ")).await;
    log.ingest("session/update", &chunk("all passed")).await;
    let live = deltas(&drain(&mut events));
    assert_eq!(live.len(), 3);
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    assert!(deltas(&seen).is_empty(), "live chunks must not be repeated");
    let writes = store.writes.lock().clone();
    assert_eq!(writes.len(), expected_writes);
    assert!(writes.iter().all(|batch| batch == &writes[0]));
    let rows = store
        .inner
        .swarm_items_after("agent-1", 0, 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].item_id, live[0].item_id);
    assert_eq!(rows[1].item_id, live[1].item_id);
    let turn = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .unwrap()
        .unwrap();
    if confirmed {
        assert_eq!(turn.status, TurnStatus::Completed);
        assert_eq!(rows, writes[0]);
        assert_eq!(rows[1].payload["phase"], "final_answer");
        assert_eq!(rows[1].payload["text"], "tests: all passed");
        assert_eq!(
            items(&seen),
            rows.iter().map(SwarmItemRow::to_view).collect::<Vec<_>>()
        );
        assert!(official_types(&seen).contains(&"agent.session.turn.completed"));
    } else {
        assert_eq!(turn.status, TurnStatus::Failed);
        assert!(items(&seen).is_empty());
        assert!(!official_types(&seen).contains(&"agent.session.turn.completed"));
    }
}

// 仅在指定操作注入故障，保留与 turns.retrieve 相同的读路径。
macro_rules! forward_store_methods {
    ($(async fn $method:ident($($arg:ident: $arg_type:ty),*) -> $ret:ty;)*) => {
        #[async_trait::async_trait]
        impl SwarmStore for OutputStore {
            async fn swarm_upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError> {
                if self.fault == Fault::TerminalUpsert && !row.status.is_open() {
                    return Err(StoreError::Unavailable("注入终态 upsert 失败".into()));
                }
                self.inner.swarm_upsert_turn(row).await
            }

            async fn swarm_append_items(&self, rows: &[SwarmItemRow], progress: Option<SwarmSessionUpdate>) -> Result<(), StoreError> {
                self.write_output(rows, progress).await
            }

            async fn swarm_items_after(&self, logical_id: &str, after: u64, limit: u32) -> Result<Vec<SwarmItemRow>, StoreError> {
                if self.fault == Fault::Unreadable {
                    return Err(StoreError::Unavailable("injected read failure".into()));
                }
                self.inner.swarm_items_after(logical_id, after, limit).await
            }

            $(async fn $method(&self, $($arg: $arg_type),*) -> $ret {
                self.inner.$method($($arg),*).await
            })*
        }
    };
}

forward_store_methods! {
    async fn swarm_upsert_session(row: SwarmSessionRow) -> Result<(), StoreError>;
    async fn swarm_create_hosted_session(row: SwarmSessionRow, binding: SwarmBindingRow, require_existing: bool) -> Result<(), StoreError>;
    async fn swarm_get_session(logical_id: &str) -> Result<Option<SwarmSessionRow>, StoreError>;
    async fn swarm_update_session(update: SwarmSessionUpdate) -> Result<(), StoreError>;
    async fn swarm_patch_session(patch: SwarmSessionPatch) -> Result<(), StoreError>;
    async fn swarm_list_sessions(window: &SessionsWindow) -> Result<Vec<SwarmSessionRow>, StoreError>;
    async fn swarm_unsettled_sessions(after: Option<&str>, limit: u32) -> Result<Vec<SwarmSessionRow>, StoreError>;
    async fn swarm_delete_session(logical_id: &str) -> Result<(), StoreError>;
    async fn swarm_append_item(row: SwarmItemRow) -> Result<(), StoreError>;
    async fn swarm_items_before(logical_id: &str, before: Option<u64>, limit: u32) -> Result<Vec<SwarmItemRow>, StoreError>;
    async fn swarm_item_page(logical_id: &str, order: ItemOrder, after: Option<u64>, limit: u32) -> Result<SwarmItemPage, StoreError>;
    async fn swarm_last_seq(logical_id: &str) -> Result<u64, StoreError>;
    async fn swarm_get_item(logical_id: &str, item_id: &str) -> Result<Option<SwarmItemRow>, StoreError>;
    async fn swarm_put_input(row: SwarmInputRow) -> Result<InputPut, StoreError>;
    async fn swarm_get_input(logical_id: &str, input_id: &str) -> Result<Option<SwarmInputRow>, StoreError>;
    async fn swarm_set_input_state(logical_id: &str, input_id: &str, state: crate::domain::InputState) -> Result<bool, StoreError>;
    async fn swarm_put_binding(row: SwarmBindingRow) -> Result<(), StoreError>;
    async fn swarm_get_binding(logical_env_id: &str) -> Result<Option<SwarmBindingRow>, StoreError>;
    async fn swarm_environment_in_use(logical_env_id: &str) -> Result<bool, StoreError>;
    async fn swarm_delete_binding_if_unreferenced(logical_env_id: &str) -> Result<bool, StoreError>;
    async fn swarm_list_bindings(after: Option<&str>, order: ItemOrder, limit: u32) -> Result<Vec<SwarmBindingRow>, StoreError>;
    async fn swarm_record_turn_usage(logical_id: &str, turn_id: &str, created_at: i64, started_at: Option<i64>, usage: &serde_json::Value) -> Result<(), StoreError>;
    async fn swarm_get_turn(logical_id: &str, turn_id: &str) -> Result<Option<SwarmTurnRow>, StoreError>;
    async fn swarm_latest_failed_turn(logical_id: &str) -> Result<Option<SwarmTurnRow>, StoreError>;
    async fn swarm_turn_page(logical_id: &str, window: &TurnsWindow) -> Result<Vec<SwarmTurnRow>, StoreError>;
    async fn swarm_session_usage_turns(logical_id: &str, limit: u32) -> Result<Vec<SwarmTurnUsageRow>, StoreError>;
    async fn swarm_turn_usage_window(start_at: i64, end_at: i64, limit: u32) -> Result<Vec<SwarmTurnUsageRow>, StoreError>;
    async fn swarm_close_open_turns(logical_id: &str, status: TurnStatus, completed_at: i64, error: Option<serde_json::Value>) -> Result<u64, StoreError>;
    async fn swarm_transition_turns(logical_id: &str, turn_id: Option<&str>, transition: crate::store::TurnTransition) -> Result<u64, StoreError>;
    async fn swarm_has_open_turn(logical_id: &str) -> Result<bool, StoreError>;
}
