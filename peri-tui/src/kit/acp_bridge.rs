//! ACP 事件 → Atom 桥接后台 task。
//!
//! 从 mpsc::Receiver 接收已解码的 ACP 事件，
//! 经 acp_events::dispatch_for_bridge 处理后写入全局 Atom。
//! Phase 2 完整实现——main_loop fan-out 后独立消费。

use crate::acp_client::AcpTuiClient;
use crate::kit::acp_events;
use crate::kit::acp_events::BridgeState;
use crate::kit::acp_events::PublicationIntent;
use crate::kit::acp_events::SessionPhase;
use crate::kit::acp_events::StreamingMode;
use crate::kit::acp_types::{AcpEventData, AcpEventWithEpoch, CurrentTurn};
use crate::kit::atoms;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// notifier → bridge 队列容量。桥接消费落后时由有界队列限制内存；
/// notifier 以 `.await` 等待空位，从而把背压传回 notification 队列。
pub(crate) const BRIDGE_QUEUE_CAPACITY: usize = 4096;

#[cfg(test)]
use std::cell::RefCell;

/// 不含用户内容的确定性性能计数快照。
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PerfCounters {
    pub received_main_chunks: u64,
    pub received_subagent_chunks: u64,
    pub intermediate_publications: u64,
    pub terminal_publications: u64,
    pub reset_publications: u64,
    pub projections: u64,
    pub projection_copied_bytes: u64,
    pub assistant_clone_calls: u64,
    pub assistant_clone_bytes: u64,
    pub full_parses: u64,
    pub full_parsed_bytes: u64,
    pub tail_parses: u64,
    pub tail_parsed_bytes: u64,
    pub materialized_lines: u64,
    pub wrap_recalculated_lines: u64,
    pub aggregate_allocations: u64,
    pub aggregate_copied_items: u64,
    /// 折叠 pass 实际写回的条目数（稳态应为 0——[G3] 只读扫描）。
    pub fold_pass_writes: u64,
    pub history_fold_visits: u64,
    pub tool_hash_calls: u64,
    pub tool_hash_bytes: u64,
    /// `push_view_models` 各阶段累计纳秒（组装 / 折叠 pass / todo 摘要 / 写快照）
    /// ——长会话下按阶段定位成本归属，配合 `acp_events_test/perf_probe_test.rs`。
    pub stage_assemble_ns: u64,
    pub stage_fold_ns: u64,
    pub stage_todo_ns: u64,
    pub stage_write_ns: u64,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PerfCounter {
    IntermediatePublication,
    TerminalPublication,
    ResetPublication,
    Projection,
    ProjectionCopiedBytes,
    AssistantCloneCalls,
    AssistantCloneBytes,
    WrapRecalculatedLines,
    AggregateAllocation,
    AggregateCopiedItems,
    FoldPassWrites,
    HistoryFoldVisits,
    ToolHashCalls,
    ToolHashBytes,
    StageAssembleNs,
    StageFoldNs,
    StageTodoNs,
    StageWriteNs,
}

#[cfg(test)]
thread_local! {
    static PERF_COUNTERS: RefCell<PerfCounters> = RefCell::new(PerfCounters::default());
}

#[cfg(test)]
pub(crate) fn observe_perf(counter: PerfCounter, value: u64) {
    PERF_COUNTERS.with(|counters| {
        let counters = &mut *counters.borrow_mut();
        match counter {
            PerfCounter::IntermediatePublication => counters.intermediate_publications += value,
            PerfCounter::TerminalPublication => counters.terminal_publications += value,
            PerfCounter::ResetPublication => counters.reset_publications += value,
            PerfCounter::Projection => counters.projections += value,
            PerfCounter::ProjectionCopiedBytes => counters.projection_copied_bytes += value,
            PerfCounter::AssistantCloneCalls => counters.assistant_clone_calls += value,
            PerfCounter::AssistantCloneBytes => counters.assistant_clone_bytes += value,
            PerfCounter::WrapRecalculatedLines => counters.wrap_recalculated_lines += value,
            PerfCounter::AggregateAllocation => counters.aggregate_allocations += value,
            PerfCounter::AggregateCopiedItems => counters.aggregate_copied_items += value,
            PerfCounter::FoldPassWrites => counters.fold_pass_writes += value,
            PerfCounter::HistoryFoldVisits => counters.history_fold_visits += value,
            PerfCounter::ToolHashCalls => counters.tool_hash_calls += value,
            PerfCounter::ToolHashBytes => counters.tool_hash_bytes += value,
            PerfCounter::StageAssembleNs => counters.stage_assemble_ns += value,
            PerfCounter::StageFoldNs => counters.stage_fold_ns += value,
            PerfCounter::StageTodoNs => counters.stage_todo_ns += value,
            PerfCounter::StageWriteNs => counters.stage_write_ns += value,
        }
    });
}

#[cfg(test)]
pub(crate) fn reset_perf_counters() {
    PERF_COUNTERS.with(|counters| *counters.borrow_mut() = PerfCounters::default());
    peri_tui_components::markdown::metrics::reset();
}

#[cfg(test)]
pub(crate) fn perf_counters() -> PerfCounters {
    let mut counters = PERF_COUNTERS.with(|counters| *counters.borrow());
    // Markdown 解析器位于 peri-tui-components，计数在那里累加；这里做快照合并，
    // 保持既有测试对 full_parses / tail_parses 等字段的断言。
    let markdown = peri_tui_components::markdown::metrics::snapshot();
    counters.full_parses = markdown.full_parses;
    counters.full_parsed_bytes = markdown.full_parsed_bytes;
    counters.tail_parses = markdown.tail_parses;
    counters.tail_parsed_bytes = markdown.tail_parsed_bytes;
    counters.materialized_lines = markdown.materialized_lines;
    counters
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublicationReason {
    Intermediate,
    Terminal,
    Reset,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PublicationObservation {
    pub generation: u64,
    pub source_version: u64,
    pub reason: PublicationReason,
}

#[cfg(test)]
pub(crate) fn observe_publication(observation: PublicationObservation) {
    let counter = match observation.reason {
        PublicationReason::Intermediate => PerfCounter::IntermediatePublication,
        PublicationReason::Terminal => PerfCounter::TerminalPublication,
        PublicationReason::Reset => PerfCounter::ResetPublication,
    };
    observe_perf(counter, 1);
}

/// WP-02 可注入的纯 deadline seam；WP-01 不改变 publication cadence。
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DeterministicClock {
    now_ms: u64,
}

#[cfg(test)]
impl DeterministicClock {
    #[must_use]
    pub(crate) fn now_ms(self) -> u64 {
        self.now_ms
    }

    pub(crate) fn advance_ms(&mut self, delta: u64) {
        self.now_ms = self.now_ms.saturating_add(delta);
    }
}

#[cfg(test)]
pub(crate) fn run_synthetic_eager_burst(bytes: usize, chunk_bytes: usize) -> PerfCounters {
    crate::kit::atoms::init_atoms();
    reset_perf_counters();
    let mut state = synthetic_scheduler_state();
    let mut remaining = bytes;
    while remaining > 0 {
        let len = remaining.min(chunk_bytes.max(1));
        state.current_turn.append_text(&"x".repeat(len), Some("m1"));
        acp_events::push_view_models(&mut state);
        remaining -= len;
    }
    perf_counters()
}

#[cfg(test)]
fn synthetic_scheduler_state() -> BridgeState {
    BridgeState {
        child_runs: Default::default(),
        variant: 0,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase: SessionPhase::PromptRunning,
        popup_kind: None,
        generation: 0,
        active_session_id: "release-harness".into(),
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
        publication_intent: Default::default(),
        folded_history: Default::default(),
        window: Default::default(),
    }
}

#[cfg(test)]
pub(crate) fn run_synthetic_scheduler_burst(
    bytes: usize,
    chunk_bytes: usize,
) -> (u64, PerfCounters) {
    crate::kit::atoms::init_atoms();
    reset_perf_counters();
    let mut state = synthetic_scheduler_state();
    let mut scheduler = PublicationScheduler::default();
    let now = peri_time::monotonic_now();
    let mut remaining = bytes;
    let mut first = true;
    while remaining > 0 {
        let len = remaining.min(chunk_bytes.max(1));
        state.current_turn.append_text(&"x".repeat(len), Some("m1"));
        scheduler.accept_at(
            if first {
                PublicationIntent::Immediate
            } else {
                PublicationIntent::Deferred
            },
            &mut state,
            now,
        );
        first = false;
        remaining -= len;
    }
    scheduler.accept_at(PublicationIntent::Immediate, &mut state, now);
    (state.generation, perf_counters())
}

const PUBLICATION_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Debug, Default)]
struct PublicationScheduler {
    pending_deadline: Option<peri_time::Instant>,
    bg_pending_deadline: Option<peri_time::Instant>,
    token: u64,
    /// 与 projection cache 无关，记录已接收但尚未发布的 canonical 更新。
    unpublished: bool,
    pending_mode: Option<StreamingMode>,
    last_streaming_mode: Option<StreamingMode>,
}

impl PublicationScheduler {
    fn invalidate(&mut self) {
        self.pending_deadline = None;
        self.bg_pending_deadline = None;
        self.token = self.token.wrapping_add(1);
        self.unpublished = false;
        self.pending_mode = None;
        self.last_streaming_mode = None;
    }

    fn accept(&mut self, intent: PublicationIntent, state: &mut BridgeState) {
        self.accept_at(intent, state, peri_time::monotonic_now());
    }

    fn accept_at(
        &mut self,
        intent: PublicationIntent,
        state: &mut BridgeState,
        now: peri_time::Instant,
    ) {
        let mode = crate::kit::acp_events::current_streaming_mode();
        if self.pending_mode.is_some_and(|scheduled| scheduled != mode) {
            self.pending_deadline = None;
            self.pending_mode = None;
        }
        match intent {
            PublicationIntent::None => {}
            PublicationIntent::Published => {
                crate::kit::bg_task_live::publish_pending_streams();
                self.invalidate();
            }
            PublicationIntent::Immediate => {
                crate::kit::bg_task_live::publish_pending_streams();
                self.invalidate();
                acp_events::push_view_models(state);
                self.last_streaming_mode = Some(mode);
            }
            PublicationIntent::Deferred => {
                self.unpublished = true;
                self.pending_mode = None;
                self.pending_deadline
                    .get_or_insert(now + PUBLICATION_INTERVAL);
            }
            PublicationIntent::Streaming => {
                self.unpublished = true;
                if self.last_streaming_mode == Some(StreamingMode::None)
                    && mode != StreamingMode::None
                {
                    self.accept_at(PublicationIntent::Immediate, state, now);
                } else if mode != StreamingMode::None && self.pending_deadline.is_none() {
                    self.pending_mode = Some(mode);
                    self.pending_deadline = Some(now + PUBLICATION_INTERVAL);
                }
                self.last_streaming_mode = Some(mode);
            }
            PublicationIntent::Hidden => {
                self.unpublished = true;
                self.last_streaming_mode = Some(mode);
            }
        }
        self.schedule_background_at(now);
    }

    fn schedule_background_at(&mut self, now: peri_time::Instant) {
        if crate::kit::bg_task_live::has_pending_streams() {
            self.bg_pending_deadline
                .get_or_insert(now + PUBLICATION_INTERVAL);
        }
    }

    fn next_deadline(&self) -> Option<peri_time::Instant> {
        self.pending_deadline
            .into_iter()
            .chain(self.bg_pending_deadline)
            .min()
    }

    fn fire_at(&mut self, state: &mut BridgeState, now: peri_time::Instant) -> bool {
        let bg_published = self
            .bg_pending_deadline
            .is_some_and(|deadline| now >= deadline);
        if bg_published {
            self.bg_pending_deadline = None;
            crate::kit::bg_task_live::publish_pending_streams();
        }
        let Some(deadline) = self.pending_deadline else {
            return bg_published;
        };
        if now < deadline {
            return bg_published;
        }
        self.pending_deadline = None;
        if self
            .pending_mode
            .take()
            .is_some_and(|mode| mode != crate::kit::acp_events::current_streaming_mode())
        {
            self.last_streaming_mode = Some(crate::kit::acp_events::current_streaming_mode());
            return false;
        }
        // 历史回放与明确 projection 读取都不能吞掉待发布事实。
        acp_events::push_view_models(state);
        self.unpublished = false;
        true
    }
}

/// L6: 抽取 BRIDGE_RESET_COUNTER 变更时的 state 重置逻辑，rx.recv() 与
/// tick_interval.tick() 两条分支共用。行为必须与原 rx 分支内联代码完全等价：
/// 更新 last_reset_counter、刷 active_session_id、清空 committed /
/// current_turn / generation / phase / popup_kind / 代际与 request_id、
/// 清 INPUT_BUFFER、push_view_models_for_reset。
fn apply_bridge_reset(state: &mut BridgeState, last_reset_counter: &mut u64, counter: u64) -> u64 {
    let old = *last_reset_counter;
    // 同会话 reset 边界保留 compact 完成提示，无论计数器由哪条 bridge 分支先观察到。
    // 变量名沿史（replay 路径已随 REQ-C02 / A12 移除，语义只剩「active session 未变」）：
    // manual compact 之后不再有同会话 replay，提示的正常去处是当前视图（TurnDone
    // 消费清空），这里只在 reset 边界搬运、不丢提示。线程切换必须消费掉待重建提示：
    // 否则旧线程的完成提示会串到新线程。
    let replay_session_id = state.active_session_id.clone();
    let active_session_id = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let same_session_replay =
        !replay_session_id.is_empty() && replay_session_id == active_session_id;
    let pending_note = if same_session_replay {
        atoms::PENDING_COMPACT_NOTE.state().read().clone()
    } else {
        None
    };
    *last_reset_counter = counter;
    state.active_session_id = active_session_id;
    state.committed = im::Vector::new();
    state.window.reset();
    // consumer 侧请求状态由同步的会话边界（`project_session_boundary`）负责清空。
    // bridge 只是迟到地观察到同一个计数器；此处再清一次会抹掉新会话刚发出的首个
    // `history.open`，其响应随后被判过期，首屏因此永远为空。
    crate::kit::history_window::clear_window_viewport();
    crate::kit::atoms::HISTORY_DETAIL.set(None);
    state.current_turn.reset();
    if same_session_replay {
        state.child_runs.restore(&mut state.current_turn);
    } else {
        state.child_runs.clear();
    }

    state.folded_history = Default::default();
    state.publication_intent = PublicationIntent::None;
    state.generation = 0;
    state.turn_generation = 0;
    state.last_prompt_generation = 0;
    state.current_request_id = None;
    state.pending_cache_usage = None;
    state.phase = SessionPhase::Idle;
    state.popup_kind = None;
    state.last_submitted_text = None;
    state.last_pushed_text_len = 0;
    state.last_pushed_reasoning_len = 0;
    state.last_successful_todos = None;
    state.todo_baseline_sequence = None;
    state.next_todo_sequence = 0;
    state.todo_call_inputs.clear();
    atoms::INPUT_BUFFER.state().write().clear();
    if let Some(text) = pending_note {
        use crate::kit::tui_render_unit::{TuiNoteLevel, tui_hash_str};
        state
            .current_turn
            .push_system_note(text.clone(), TuiNoteLevel::Info, tui_hash_str(&text));
        atoms::PENDING_COMPACT_NOTE.set(None);
    } else if !same_session_replay {
        // 提示属于另一个会话里已完成的 compact，普通线程切换后绝不能重现。
        atoms::PENDING_COMPACT_NOTE.set(None);
    }
    acp_events::push_view_models_for_reset();
    if state.current_turn.has_unprojected_changes() {
        acp_events::push_view_models(state);
    }
    old
}

fn flush_on_receiver_close(
    state: &mut BridgeState,
    scheduler: &mut PublicationScheduler,
    last_reset_counter: &mut u64,
) {
    let pending_publication = scheduler.unpublished || scheduler.pending_deadline.is_some();
    scheduler.invalidate();
    let counter = atoms::BRIDGE_RESET_COUNTER.get();
    if counter != *last_reset_counter {
        apply_bridge_reset(state, last_reset_counter, counter);
    } else if pending_publication || state.current_turn.has_unprojected_changes() {
        acp_events::push_view_models(state);
    }
    crate::kit::bg_task_live::publish_pending_streams();
}

fn accepts_event_session(
    event: &AcpEventData,
    active_session_id: &str,
    incoming_session_id: &str,
    just_reset: bool,
) -> bool {
    if matches!(
        event,
        AcpEventData::HitlPending(_) | AcpEventData::AskUser(_)
    ) {
        return !active_session_id.is_empty()
            && !incoming_session_id.is_empty()
            && active_session_id == incoming_session_id;
    }
    if just_reset {
        incoming_session_id.is_empty() || incoming_session_id == active_session_id
    } else {
        active_session_id.is_empty()
            || incoming_session_id.is_empty()
            || incoming_session_id == active_session_id
    }
}

/// 启动 ACP 事件桥接后台任务。
///
/// 从独立的 mpsc::Receiver 读取 ACP 事件（main_loop 会 fan-out），
/// 维护 BridgeState 内部状态，每次事件后写入 VIEW_MODELS / ACP_STATE Atom，
/// 触发 ratatui-kit 组件重渲染。
pub fn spawn_acp_bridge(
    rx: mpsc::Receiver<AcpEventWithEpoch>,
    shutdown: CancellationToken,
    client: AcpTuiClient,
) -> tokio::task::JoinHandle<()> {
    spawn_acp_bridge_inner(rx, shutdown, Some(client), None)
}

fn spawn_acp_bridge_inner(
    mut rx: mpsc::Receiver<AcpEventWithEpoch>,
    shutdown: CancellationToken,
    client: Option<AcpTuiClient>,
    observed: Option<mpsc::UnboundedSender<bool>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut state = BridgeState {
            child_runs: Default::default(),
            variant: 0,
            committed: im::Vector::new(),
            current_turn: CurrentTurn::new(),
            phase: SessionPhase::Idle,
            popup_kind: None,
            generation: 0,
            active_session_id: String::new(),
            compact_just_completed: false,
            last_submitted_text: None,
            last_pushed_text_len: 0,
            last_pushed_reasoning_len: 0,
            last_successful_todos: None,
            todo_baseline_sequence: None,
            next_todo_sequence: 0,
            todo_call_inputs: std::collections::HashMap::new(),
            turn_generation: 0,
            last_prompt_generation: 0,
            current_request_id: None,
            pending_cache_usage: None,
            publication_intent: Default::default(),
            folded_history: Default::default(),
            window: crate::kit::history_window::HistoryWindow::new(
                crate::kit::history_window::HistoryWindowConfig {
                    history_window_v1: crate::kit::atoms::HISTORY_WINDOW_V1.get(),
                    ..Default::default()
                },
            ),
        };

        // 追踪 BRIDGE_RESET_COUNTER——submit_consumer 的 /clear / thread_load
        // 递增此计数器，bridge 检测到变更时立即清空 committed，
        // 防止旧 session 的 ViewModel 在新 session 中残留。
        let mut last_reset_counter: u64 = 0;
        let mut scheduler = PublicationScheduler::default();

        // 每秒检测 BRIDGE_RESET_COUNTER + 刷新 running Bash 计时
        let mut tick_interval = peri_time::interval(std::time::Duration::from_secs(1));
        tick_interval.set_missed_tick_behavior(peri_time::MissedTickBehavior::Skip);

        loop {
            scheduler.schedule_background_at(peri_time::monotonic_now());
            let deadline = scheduler.next_deadline().unwrap_or_else(|| {
                peri_time::monotonic_now() + std::time::Duration::from_secs(86_400)
            });
            tokio::select! {
                _ = shutdown.cancelled() => {
                    scheduler.invalidate();
                    break;
                },
                _ = peri_time::sleep_until(deadline), if scheduler.next_deadline().is_some() => {
                    let counter = atoms::BRIDGE_RESET_COUNTER.get();
                    if counter != last_reset_counter {
                        scheduler.invalidate();
                        apply_bridge_reset(&mut state, &mut last_reset_counter, counter);
                    } else {
                        scheduler.fire_at(&mut state, peri_time::monotonic_now());
                    }
                },
                _ = tick_interval.tick() => {
                    // L6: tick 分支也需检测 BRIDGE_RESET_COUNTER——否则 /clear 或
                    // thread_load 在 rx 空闲期递增 counter 时，tick 仍会把旧
                    // committed 写回 VIEW_MODELS，造成旧 session 残留。
                    let counter = atoms::BRIDGE_RESET_COUNTER.get();
                    if counter != last_reset_counter {
                        scheduler.invalidate();
                        apply_bridge_reset(&mut state, &mut last_reset_counter, counter);
                        continue;
                    }
                    if state.current_turn.has_running_bash_tool() {
                        state.current_turn.invalidate_cache();

                        use crate::kit::acp_events::StreamingMode;
                        let mode_is_none =
                            matches!(crate::kit::acp_events::current_streaming_mode(), StreamingMode::None);
                        if !mode_is_none {
                            scheduler.accept(PublicationIntent::Immediate, &mut state);
                        }
                    }
                }
                event = rx.recv() => {
                    match event {
                        None => {
                            flush_on_receiver_close(
                                &mut state,
                                &mut scheduler,
                                &mut last_reset_counter,
                            );
                            break;
                        },
                        Some(epoch_event) => {
                            // 先检测 BRIDGE_RESET_COUNTER 变更 → 重置 state
                            // （reset 内部会更新 state.active_session_id，
                            //  因此 session_id filter 必须在 reset 之后执行）
                            let counter = atoms::BRIDGE_RESET_COUNTER.get();
                            let just_reset = counter != last_reset_counter;
                            if just_reset {
                                scheduler.invalidate();
                                apply_bridge_reset(&mut state, &mut last_reset_counter, counter);
                            }

                            let interaction_owner = match &epoch_event.event {
                                AcpEventData::HitlPending(pending) => Some(pending.owner.clone()),
                                AcpEventData::AskUser(pending) => Some(pending.owner.clone()),
                                _ => None,
                            };

                            if let (Some(owner), Some(client)) =
                                (interaction_owner, client.as_ref())
                            {
                                let event = epoch_event.event;
                                let published = client
                                    .publish_if_owned(&owner, || {
                                        let intent = acp_events::dispatch_for_bridge(&mut state, &event);
                                        scheduler.accept(intent, &mut state);
                                    })
                                    .await;
                                if let Some(tx) = &observed {
                                    let _ = tx.send(published);
                                }
                                continue;
                            }

                            if !accepts_event_session(
                                &epoch_event.event,
                                &state.active_session_id,
                                &epoch_event.active_session_id,
                                just_reset,
                            ) {
                                if let AcpEventData::HistoryWindowPageLoaded { context, .. } =
                                    &epoch_event.event
                                {
                                    // 页事件被会话过滤丢弃后不会再进入合并/结算路径，
                                    // 必须归还 consumer 预留；否则当前窗口的 open 会
                                    // 一直被 PendingMerge 拒绝。
                                    crate::kit::history_page_consumer::abandon_window_request(
                                        &context.request_id,
                                    );
                                    crate::kit::quest::mark_history_partial(
                                        &context.session_id,
                                        context.epoch,
                                    );
                                }
                                tracing::debug!(
                                    event_sid = %epoch_event.active_session_id,
                                    state_sid = %state.active_session_id,
                                    "[SESSION_FILTER] dropping unowned event"
                                );
                                if let Some(tx) = &observed {
                                    let _ = tx.send(false);
                                }
                                continue;
                            }

                            let child_origin = epoch_event.child_origin;
                            let same_view = epoch_event.view_epoch == counter;
                            if let Some(origin) = child_origin.as_ref()
                                && crate::kit::child_run_routing::is_child_preview_event(&epoch_event.event) {
                                if !state.child_runs.accept(&epoch_event.event, origin, same_view) {
                                    if let Some(tx) = &observed { let _ = tx.send(false); }
                                    continue;
                                }
                                if !matches!(epoch_event.event, AcpEventData::SubagentStarted { .. })
                                    && !state.current_turn.accepts_subagent_execution(
                                        &origin.child_thread_id, &origin.execution,
                                    )
                                    && !atoms::BG_AGENT_IDS.state().read().contains(&origin.child_thread_id) {
                                    if let Some(tx) = &observed { let _ = tx.send(false); }
                                    continue;
                                }
                            }
                            let started = matches!(epoch_event.event, AcpEventData::SubagentStarted { .. });
                            if started && let Some(origin) = child_origin.as_ref() {
                                let retired = state.current_turn.prepare_subagent_execution(
                                    &origin.child_thread_id, &origin.execution,
                                );
                                if !retired.is_empty() {
                                    let overrides_state = atoms::FOLD_OVERRIDES.state();
                                    let mut overrides = overrides_state.write();
                                    for id in retired {
                                        overrides.remove(&crate::kit::tui_render_unit::FoldKey::SubAgent(id));
                                    }
                                    overrides.shrink_to_fit();
                                }
                            }
                            let event = epoch_event.event;
                            let history_loaded = match &event {
                                AcpEventData::HistoryLoadCompleted {
                                    session_id,
                                    epoch,
                                    load_generation,
                                } => Some((session_id.clone(), *epoch, load_generation.clone())),
                                _ => None,
                            };

                            let intent = acp_events::dispatch_trusted_structured_for_bridge(
                                &mut state,
                                event,
                            );
                            if started && let Some(origin) = child_origin.as_ref() {
                                state.current_turn.bind_subagent_execution(&origin.child_thread_id, &origin.execution);
                                if !same_view {
                                    state.current_turn.mark_subagent_preview_incomplete(&origin.child_thread_id, &origin.execution);
                                }
                            }
                            scheduler.accept(intent, &mut state);
                            if let Some((session_id, epoch, load_generation)) = history_loaded {
                                match (epoch, load_generation) {
                                    (Some(epoch), _) => {
                                        crate::kit::quest::complete_history_load(&session_id, epoch);
                                    }
                                    (None, Some(generation)) => {
                                        crate::kit::quest::complete_history_load_generation(
                                            &session_id,
                                            &generation,
                                        );
                                    }
                                    (None, None) => {}
                                }
                            }

                            if let Some(tx) = &observed {
                                let _ = tx.send(true);
                            }
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
pub(crate) fn spawn_acp_bridge_observed(
    rx: mpsc::Receiver<AcpEventWithEpoch>,
    shutdown: CancellationToken,
    observed: mpsc::UnboundedSender<bool>,
) -> tokio::task::JoinHandle<()> {
    spawn_acp_bridge_inner(rx, shutdown, None, Some(observed))
}

#[cfg(test)]
pub(crate) fn spawn_acp_bridge_observed_with_client(
    rx: mpsc::Receiver<AcpEventWithEpoch>,
    shutdown: CancellationToken,
    client: AcpTuiClient,
    observed: mpsc::UnboundedSender<bool>,
) -> tokio::task::JoinHandle<()> {
    spawn_acp_bridge_inner(rx, shutdown, Some(client), Some(observed))
}

#[cfg(test)]
#[path = "acp_bridge_test.rs"]
mod tests;

#[cfg(test)]
#[path = "bg_publication_test.rs"]
mod bg_publication_tests;

#[cfg(test)]
#[path = "publication_test.rs"]
mod publication_tests;
