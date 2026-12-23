//! S5.4 窗口请求/结算状态机：open/page/seek、单在途 + 单待合并、迟到页丢弃。
//!
//! 只有 `HISTORY_WINDOW_V1` 开关与连接能力同时为真时启用；否则旧 `HISTORY_PAGING`
//! 路径保持不变。桥接任务拥有 `HistoryWindow`，本模块只维护客户端侧请求身份、预留账目
//! 与在途/待合并状态。

//! 触发侧（滚动/gap 恢复）在 S5.4/S5.6 接线前由单元测试覆盖；保留未使用告警豁免。

#![allow(dead_code)]

use std::time::Instant;

use serde_json::Value;
use tracing::{debug, warn};

use crate::acp_client::AcpTuiClient;
use crate::kit::acp_types::{AcpEventData, AcpEventWithEpoch};
use crate::kit::atoms;
use crate::kit::history_paging::WindowGeneration;
use crate::kit::history_paging::{
    self, WINDOW_DEFAULT_BYTE_BUDGET, WINDOW_PAGE_LIMIT, WindowDirection, WindowOpenRequest,
    WindowPageCursor, WindowPageRequest, WindowPageResponse, WindowRequest, WindowRequestAnchor,
    WindowSeekRequest,
};
use crate::kit::history_window::{
    GapId, PageReservation, PersistentEntryKey, WindowIdentity, WindowLimits,
};

use super::boundary::ReceivedPageBoundary;

pub(super) const WINDOW_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
pub(super) const RETRY_BASE_MS: u64 = 1_000;
pub(super) const RETRY_MAX_MS: u64 = 30_000;

/// 页在桥接布局里的插入方向。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowPagePlacement {
    #[default]
    Tail,
    BeforeFirst,
}

/// 一次窗口请求的本地身份。`requestId` 不进入响应，由 consumer 自己配对。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowRequestContext {
    pub request_id: String,
    pub session_id: String,
    pub identity: WindowIdentity,
    pub window_generation: u64,
    pub reserved_bytes: usize,
    pub placement: WindowPagePlacement,
    /// Open 响应没有先验 snapshot，跳过 wire 身份比对，只校验 session。
    pub is_open: bool,
    /// 请求发出时的本地展示代次（`VIEW_MODELS.generation`）。迟到 open 用它与
    /// 桥接当前代次比较：期间有新消息发布过，就不能整体清空 `committed`。
    pub display_generation: u64,
    /// 请求受理时的 `BRIDGE_RESET_COUNTER`；跨会话边界后的响应/页不得被接纳。
    pub epoch: u64,
    /// 该请求用于补哪个缺口；响应必须原位填回，不能追加到尾部。
    pub gap: Option<GapId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowConsumerRequest {
    Open {
        request_id: String,
        session_id: String,
        direction: WindowDirection,
        limit: u16,
        byte_budget: u32,
        epoch: u64,
    },
    Page {
        context: WindowRequestContext,
        cursor: WindowPageCursor,
        limit: u16,
    },
    Seek {
        context: WindowRequestContext,
        anchor: PersistentEntryKey,
        before_limit: u16,
        after_limit: u16,
    },
}

impl WindowConsumerRequest {
    #[must_use]
    pub(super) fn request_id(&self) -> &str {
        match self {
            Self::Open { request_id, .. } => request_id,
            Self::Page { context, .. } | Self::Seek { context, .. } => &context.request_id,
        }
    }

    #[must_use]
    pub(crate) fn session_id(&self) -> &str {
        match self {
            Self::Open { session_id, .. } => session_id,
            Self::Page { context, .. } | Self::Seek { context, .. } => &context.session_id,
        }
    }

    #[must_use]
    pub(super) fn reserved_bytes(&self) -> usize {
        match self {
            Self::Open { .. } => WindowLimits::default().page_target_bytes,
            Self::Page { context, .. } | Self::Seek { context, .. } => context.reserved_bytes,
        }
    }

    #[must_use]
    pub(super) fn kind(&self) -> WindowInFlightKind {
        match self {
            Self::Open {
                direction, limit, ..
            } => WindowInFlightKind::Open {
                direction: *direction,
                limit: *limit,
            },
            Self::Page { cursor, limit, .. } => WindowInFlightKind::Page {
                cursor: cursor.clone(),
                limit: *limit,
            },
            Self::Seek {
                anchor,
                before_limit,
                after_limit,
                ..
            } => WindowInFlightKind::Seek {
                anchor: anchor.clone(),
                before_limit: *before_limit,
                after_limit: *after_limit,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowInFlightKind {
    Open {
        direction: WindowDirection,
        limit: u16,
    },
    Page {
        cursor: WindowPageCursor,
        limit: u16,
    },
    Seek {
        anchor: PersistentEntryKey,
        before_limit: u16,
        after_limit: u16,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInFlight {
    pub context: WindowRequestContext,
    pub kind: WindowInFlightKind,
    pub reservation: PageReservation,
    pub(super) prepend_epoch_at_claim: u64,
    received_boundary: Option<ReceivedPageBoundary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WindowPagingStatus {
    #[default]
    Ready,
    Degraded {
        reason: String,
        retry_at: Option<Instant>,
        attempts: u32,
    },
}

impl WindowPagingStatus {
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        matches!(self, Self::Degraded { .. })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowPagingState {
    pub session_id: String,
    pub identity: Option<WindowIdentity>,
    pub window_generation: u64,
    pub read_ticket: Option<String>,
    pub before_cursor: Option<String>,
    /// 上一次可见 before 页成功发布后推进到的游标。任意新请求都会消费它。
    pub(super) scroll_before: Option<String>,
    pub after_cursor: Option<String>,
    pub in_flight: Option<WindowInFlight>,
    pub pending_merge: Option<WindowInFlight>,
    /// 最近一次被消费端接纳并交给桥接的请求。桥接随后拒绝该页时仍需
    /// 定位到同一请求（Degraded/重试），但不得命中更早窗口的请求。
    pub last_settled_request_id: Option<String>,
    pub reserved_bytes: usize,
    pub status: WindowPagingStatus,
    pub last_error: Option<String>,
    pub last_request_at: Option<Instant>,
    pub next_request_seq: u64,
    /// after 页已到 durable 末尾；open/reset 清除。
    pub newer_exhausted: bool,
    /// 最近一次结算的是尚无窗口身份的初始 open：空页已提前提交边界，拒页需回滚。
    pub last_settled_was_initial_open: bool,
    pub pending_history_completion: Option<(String, u64)>,
    pending_initial_open_rollback: Option<InitialOpenRollback>,
}

/// 初始 open 空页提前 commit 的边界快照；桥接拒页时回滚到干净窗口以便重试。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct InitialOpenRollback {
    identity: Option<WindowIdentity>,
    read_ticket: Option<String>,
    before_cursor: Option<String>,
    after_cursor: Option<String>,
}

impl InitialOpenRollback {
    fn capture(state: &WindowPagingState) -> Self {
        Self {
            identity: state.identity.clone(),
            read_ticket: state.read_ticket.clone(),
            before_cursor: state.before_cursor.clone(),
            after_cursor: state.after_cursor.clone(),
        }
    }

    fn restore(self, state: &mut WindowPagingState) {
        state.identity = self.identity;
        state.read_ticket = self.read_ticket;
        state.before_cursor = self.before_cursor;
        state.after_cursor = self.after_cursor;
    }
}

impl WindowPagingState {
    #[cfg(test)]
    pub(crate) fn has_pending_initial_open_rollback(&self) -> bool {
        self.pending_initial_open_rollback.is_some()
    }

    pub fn accepts_identity(&self, identity: &WindowIdentity) -> bool {
        self.identity.as_ref() == Some(identity)
    }

    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.status.is_degraded()
    }

    #[must_use]
    pub(super) fn reserve_limit(&self) -> usize {
        WindowLimits::default().reserved_bytes
    }
}

// `Granted` 携带完整 in-flight 上下文；其余变体只是状态标签。boxing 会改动所有匹配点，
// 收益不抵改动面。
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowClaim {
    Granted(WindowInFlight),
    Merged,
    Disabled,
    Rejected(WindowClaimRejection),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowClaimRejection {
    Degraded {
        reason: String,
    },
    /// 请求发出时的桥接重置代次与当前不一致：请求属于已离开的会话边界。
    EpochMismatch {
        requested: u64,
        current: u64,
    },
    /// 请求属于已经离开的窗口；入队后会话又切换时不得再占用新窗口的在途槽位。
    SessionMismatch {
        requested: String,
        current: String,
    },
    InFlight,
    PendingMerge,
    ReservationBudget {
        used: usize,
        limit: usize,
        requested: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowSettlement {
    Accepted(Box<WindowInFlight>),
    AcceptedEmpty,
    Stale,
    Unmatched,
    ReopenRequired,
}

#[must_use]
pub fn window_path_enabled() -> bool {
    // V2 激活时窗口状态只属于 V2 reducer；V1 窗口队列不得再收到任何请求。
    atoms::HISTORY_WINDOW_V1.get()
        && atoms::HISTORY_WINDOW_CAPABLE.get()
        && !crate::kit::history_v2::consumer::v2_path_active()
}

pub fn reset_window_paging_state() {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    // 请求序号跨会话边界继续单调：旧响应与新请求若复用同一个 `window-N`，
    // 结算层无法只凭 id 区分两者，迟到的旧响应会清掉当前请求的在途槽位。
    let next_request_seq = state.next_request_seq;
    *state = WindowPagingState::default();
    state.next_request_seq = next_request_seq;
    drop(state);
    atoms::HISTORY_WINDOW_GENERATION.set(0);
    crate::kit::history_paging::reset_empty_view_fill_budget();
}

/// 桥接窗口 `begin_window` 后同步给 consumer；后续页请求使用这个代次。
pub fn note_window_generation(generation: u64) {
    atoms::HISTORY_WINDOW_GENERATION.set(generation);
    atoms::HISTORY_WINDOW_PAGING
        .state()
        .write()
        .window_generation = generation;
}

pub fn build_window_open_request(direction: WindowDirection) -> WindowConsumerRequest {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    let request_id = next_request_id(&mut state);
    WindowConsumerRequest::Open {
        request_id,
        session_id: state.session_id.clone(),
        direction,
        limit: WINDOW_PAGE_LIMIT,
        byte_budget: WINDOW_DEFAULT_BYTE_BUDGET,
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
    }
}

/// 会话 load 成功后启动窗口浏览。返回是否成功入队。
pub(crate) fn enqueue_window_open(session_id: &str, direction: WindowDirection) -> bool {
    if !window_path_enabled() {
        return false;
    }
    reset_window_paging_state();
    let request = {
        let handle = atoms::HISTORY_WINDOW_PAGING.state();
        let mut state = handle.write();
        state.session_id = session_id.to_string();
        drop(state);
        build_window_open_request(direction)
    };
    atoms::HISTORY_WINDOW_TX
        .get()
        .is_some_and(|tx| tx.send(request).is_ok())
}

pub fn build_window_page_request(
    cursor: WindowPageCursor,
    limit: u16,
) -> Option<WindowConsumerRequest> {
    build_window_page_request_for_gap(None, cursor, limit)
}

/// 为某个缺口生成页请求；`gap` 随响应回到桥接，用于原位换回缺口。
pub fn build_window_page_request_for_gap(
    gap: Option<GapId>,
    cursor: WindowPageCursor,
    limit: u16,
) -> Option<WindowConsumerRequest> {
    if !window_path_enabled() {
        return None;
    }
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    build_page_request(&mut state, gap, cursor, limit)
}

pub(super) fn build_page_request(
    state: &mut WindowPagingState,
    gap: Option<GapId>,
    cursor: WindowPageCursor,
    limit: u16,
) -> Option<WindowConsumerRequest> {
    if state.is_degraded() {
        return None;
    }
    let identity = state.identity.clone()?;
    let request_id = next_request_id(state);
    let placement = match cursor {
        WindowPageCursor::Before(_) => WindowPagePlacement::BeforeFirst,
        WindowPageCursor::After(_) => WindowPagePlacement::Tail,
    };
    let generation = current_window_generation(state);
    Some(WindowConsumerRequest::Page {
        context: WindowRequestContext {
            request_id,
            session_id: identity.session_id.clone(),
            identity,
            window_generation: generation,
            reserved_bytes: WindowLimits::default().page_target_bytes,
            placement,
            is_open: false,
            display_generation: current_display_generation(),
            epoch: atoms::BRIDGE_RESET_COUNTER.get(),
            gap,
        },
        cursor,
        limit,
    })
}

pub fn build_window_seek_request(
    anchor: PersistentEntryKey,
    before_limit: u16,
    after_limit: u16,
) -> Option<WindowConsumerRequest> {
    build_window_seek_request_for_gap(None, anchor, before_limit, after_limit)
}

/// 为某个缺口生成 seek 请求；`gap` 随响应回到桥接，用于原位换回缺口。
pub fn build_window_seek_request_for_gap(
    gap: Option<GapId>,
    anchor: PersistentEntryKey,
    before_limit: u16,
    after_limit: u16,
) -> Option<WindowConsumerRequest> {
    if !window_path_enabled() {
        return None;
    }
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    if state.is_degraded() {
        return None;
    }
    let identity = state.identity.clone()?;
    let request_id = next_request_id(&mut state);
    let generation = current_window_generation(&state);
    Some(WindowConsumerRequest::Seek {
        context: WindowRequestContext {
            request_id,
            session_id: identity.session_id.clone(),
            identity,
            window_generation: generation,
            reserved_bytes: WindowLimits::default().page_target_bytes,
            placement: WindowPagePlacement::Tail,
            is_open: false,
            display_generation: current_display_generation(),
            epoch: atoms::BRIDGE_RESET_COUNTER.get(),
            gap,
        },
        anchor,
        before_limit,
        after_limit,
    })
}

pub(super) fn next_request_id(state: &mut WindowPagingState) -> String {
    state.next_request_seq = state.next_request_seq.saturating_add(1);
    format!("window-{}", state.next_request_seq)
}

/// 桥接代次是权威；consumer 缓存可能滞后（open 响应 settlement 早于 bridge 处理）。
pub(super) fn current_window_generation(state: &WindowPagingState) -> u64 {
    let atom = atoms::HISTORY_WINDOW_GENERATION.get();
    if atom > 0 {
        atom
    } else {
        state.window_generation
    }
}

/// 请求发起时的展示代次：桥接每次发布视图快照都会推进 `state.generation`。
pub(super) fn current_display_generation() -> u64 {
    atoms::VIEW_MODELS.state().read().generation
}

fn request_epoch(request: &WindowConsumerRequest) -> u64 {
    match request {
        WindowConsumerRequest::Open { epoch, .. } => *epoch,
        WindowConsumerRequest::Page { context, .. }
        | WindowConsumerRequest::Seek { context, .. } => context.epoch,
    }
}

/// S5.6：锚点落在 gap 时先占位，再按 gap 游标/稳定身份生成重读请求。
pub fn claim_window_request(request: &WindowConsumerRequest) -> WindowClaim {
    if !window_path_enabled() {
        return WindowClaim::Disabled;
    }
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    claim_request(&mut handle.write(), request)
}

pub(super) fn claim_request(
    state: &mut WindowPagingState,
    request: &WindowConsumerRequest,
) -> WindowClaim {
    if request.session_id() != state.session_id.as_str() {
        return WindowClaim::Rejected(WindowClaimRejection::SessionMismatch {
            requested: request.session_id().to_string(),
            current: state.session_id.clone(),
        });
    }
    let current_epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let requested_epoch = request_epoch(request);
    if requested_epoch != current_epoch {
        return WindowClaim::Rejected(WindowClaimRejection::EpochMismatch {
            requested: requested_epoch,
            current: current_epoch,
        });
    }
    let is_open = matches!(request, WindowConsumerRequest::Open { .. });
    if let WindowPagingStatus::Degraded { reason, .. } = &state.status
        && !is_open
    {
        return WindowClaim::Rejected(WindowClaimRejection::Degraded {
            reason: reason.clone(),
        });
    }
    if let Some(in_flight) = &state.in_flight {
        if in_flight.context.request_id == request.request_id() || in_flight.kind == request.kind()
        {
            return WindowClaim::Merged;
        }
        return WindowClaim::Rejected(WindowClaimRejection::InFlight);
    }
    if state.pending_merge.is_some() {
        return WindowClaim::Rejected(WindowClaimRejection::PendingMerge);
    }
    let reserved = request.reserved_bytes();
    if state.reserved_bytes.saturating_add(reserved) > state.reserve_limit() {
        return WindowClaim::Rejected(WindowClaimRejection::ReservationBudget {
            used: state.reserved_bytes,
            limit: state.reserve_limit(),
            requested: reserved,
        });
    }
    let (context, kind) = match request {
        WindowConsumerRequest::Open {
            request_id,
            session_id,
            direction,
            limit,
            epoch,
            ..
        } => (
            WindowRequestContext {
                request_id: request_id.clone(),
                session_id: session_id.clone(),
                identity: WindowIdentity::new(session_id.clone(), "", 0, ""),
                window_generation: state.window_generation,
                reserved_bytes: reserved,
                placement: if state.read_ticket.is_none() && state.is_degraded() {
                    WindowPagePlacement::BeforeFirst
                } else {
                    WindowPagePlacement::Tail
                },
                is_open: true,
                display_generation: current_display_generation(),
                epoch: *epoch,
                gap: None,
            },
            WindowInFlightKind::Open {
                direction: *direction,
                limit: *limit,
            },
        ),
        WindowConsumerRequest::Page {
            context,
            cursor,
            limit,
        } => (
            context.clone(),
            WindowInFlightKind::Page {
                cursor: cursor.clone(),
                limit: *limit,
            },
        ),
        WindowConsumerRequest::Seek {
            context,
            anchor,
            before_limit,
            after_limit,
        } => (
            context.clone(),
            WindowInFlightKind::Seek {
                anchor: anchor.clone(),
                before_limit: *before_limit,
                after_limit: *after_limit,
            },
        ),
    };
    let reservation = PageReservation {
        request_id: context.request_id.clone(),
        window_generation: context.window_generation,
        bytes: reserved,
    };
    let in_flight = WindowInFlight {
        context,
        kind,
        reservation,
        prepend_epoch_at_claim: atoms::HISTORY_PREPEND_EPOCH.get(),
        received_boundary: None,
    };
    state.scroll_before = None;
    state.in_flight = Some(in_flight.clone());
    state.reserved_bytes = state.reserved_bytes.saturating_add(reserved);
    state.last_request_at = Some(Instant::now());
    WindowClaim::Granted(in_flight)
}

pub fn settle_window_response(
    in_flight: &WindowInFlight,
    response: &WindowPageResponse,
) -> WindowSettlement {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    let Some(mut current) = state.in_flight.clone() else {
        return WindowSettlement::Unmatched;
    };
    if current.context.request_id != in_flight.context.request_id {
        return WindowSettlement::Unmatched;
    }
    let current_epoch = atoms::BRIDGE_RESET_COUNTER.get();
    if current.context.epoch != current_epoch || in_flight.context.epoch != current_epoch {
        state.in_flight = None;
        state.reserved_bytes = state
            .reserved_bytes
            .saturating_sub(current.reservation.bytes);
        return WindowSettlement::Stale;
    }
    // 当前窗口身份是权威：会话边界之后迟到的响应即使仍能匹配请求槽位，
    // 也不得进入 `pending_merge`，更不能把旧会话的 open 身份写进新窗口。
    let window_session_id = state.session_id.clone();
    if current.context.session_id != window_session_id
        || in_flight.context.session_id != window_session_id
    {
        state.in_flight = None;
        state.reserved_bytes = state
            .reserved_bytes
            .saturating_sub(current.reservation.bytes);
        return WindowSettlement::Stale;
    }
    let is_open = matches!(current.kind, WindowInFlightKind::Open { .. });
    let identity_ok = if is_open {
        response.session_id == window_session_id
    } else {
        state.identity.as_ref().is_some_and(|identity| {
            WindowGeneration {
                session_id: identity.session_id.clone(),
                session_generation: identity.session_generation.clone(),
                structure_version: identity.structure_version,
                snapshot_token: identity.snapshot_token.clone(),
                window_generation: current.context.window_generation,
                request_id: current.context.request_id.clone(),
            }
            .accepts(response, state.window_generation)
        })
    };
    if !identity_ok {
        state.in_flight = None;
        state.reserved_bytes = state
            .reserved_bytes
            .saturating_sub(current.reservation.bytes);
        return WindowSettlement::Stale;
    }
    if response.reopen_required {
        state.in_flight = None;
        state.reserved_bytes = state
            .reserved_bytes
            .saturating_sub(current.reservation.bytes);
        state.status = WindowPagingStatus::Degraded {
            reason: "history window requires reopen".into(),
            retry_at: Some(Instant::now() + retry_delay(1)),
            attempts: 1,
        };
        let session_id = current.context.session_id.clone();
        let epoch = current.context.epoch;
        let reason = state
            .last_error
            .clone()
            .unwrap_or_else(|| "history window requires reopen".into());
        drop(state);
        // 加载已开始但未接纳：置 partial 只允许首个受理请求临时 pin。
        crate::kit::quest::mark_history_partial(&session_id, epoch);
        emit_window_degraded(&session_id, &reason);
        return WindowSettlement::ReopenRequired;
    }
    state.in_flight = None;
    let boundary = ReceivedPageBoundary::from_response(&state, &current, response);
    let was_initial_open = is_open && state.identity.is_none() && state.read_ticket.is_none();
    if response.items.is_empty()
        && current.context.gap.is_none()
        && let WindowInFlightKind::Page {
            cursor: WindowPageCursor::After(request_cursor),
            ..
        } = &current.kind
        && response
            .after_cursor
            .as_deref()
            .is_none_or(|next| next == request_cursor)
    {
        state.newer_exhausted = true;
    }
    let generation = atoms::HISTORY_WINDOW_GENERATION.get();
    if generation > 0 {
        state.window_generation = generation;
    } else {
        state.window_generation = state.window_generation.saturating_add(1);
    }
    if response.items.is_empty() {
        if was_initial_open {
            // 空页立刻提交身份/票据；桥接拒页时凭快照回滚后重试。
            state.pending_initial_open_rollback = Some(InitialOpenRollback::capture(&state));
            state.last_settled_was_initial_open = true;
        } else {
            state.last_settled_was_initial_open = false;
            state.pending_initial_open_rollback = None;
        }
        boundary.commit(&mut state);
        state.last_settled_request_id = Some(current.context.request_id.clone());
        state.reserved_bytes = state
            .reserved_bytes
            .saturating_sub(current.reservation.bytes);
        return WindowSettlement::AcceptedEmpty;
    }
    if was_initial_open {
        state.last_settled_was_initial_open = true;
    } else {
        state.last_settled_was_initial_open = false;
        state.pending_initial_open_rollback = None;
    }
    let accepted = Box::new(current.clone());
    current.received_boundary = Some(boundary);
    state.last_settled_request_id = Some(current.context.request_id.clone());
    state.pending_merge = Some(current);
    WindowSettlement::Accepted(accepted)
}

/// bridge 在 admission/release 后按驻留边缘段重算窗口游标。
///
/// 窗口边界不等于单页边界：淘汰端段后，仍驻留的边缘段游标才指向被淘汰区间。
/// `after` 非空说明下游仍有可读行，旧的“已到末尾”标记必须失效。
pub(crate) fn note_window_cursors(
    request_id: Option<&str>,
    before: Option<String>,
    after: Option<String>,
) {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    if let Some(request_id) = request_id {
        // Admission can evict at the opposite edge. Commit both resulting edges together
        // only when this exact page is published. A late page cannot move a newer window.
        if let Some(boundary) = state
            .pending_merge
            .as_mut()
            .filter(|page| page.context.request_id == request_id)
            .and_then(|page| page.received_boundary.as_mut())
        {
            boundary.stage_resident_edges(before, after);
        }
        return;
    }
    if state.before_cursor != before {
        state.scroll_before = None;
    }
    state.before_cursor = before;
    state.after_cursor = after.clone();
    if after.is_some() {
        state.newer_exhausted = false;
    }
}

/// bridge 发布后结算待合并页：归还 consumer 侧预留。
pub fn finish_window_merge(request_id: &str) -> usize {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    let Some(mut pending) = state.pending_merge.clone() else {
        // 空页已提前提交边界且不进入 pending_merge：发布确认后清理回滚快照，
        // 避免残留快照被后续拒绝路径误用来恢复旧身份。
        if state.last_settled_request_id.as_deref() == Some(request_id) {
            state.last_settled_was_initial_open = false;
            state.pending_initial_open_rollback = None;
        }
        return 0;
    };
    if pending.context.request_id != request_id {
        return 0;
    }
    if let Some(boundary) = pending.received_boundary.take() {
        boundary.commit(&mut state);
    }
    state.scroll_before =
        super::triggers::published_before_cursor(&pending, state.before_cursor.as_ref());
    state.pending_merge = None;
    state.last_settled_was_initial_open = false;
    state.pending_initial_open_rollback = None;
    state.reserved_bytes = state
        .reserved_bytes
        .saturating_sub(pending.reservation.bytes);
    pending.reservation.bytes
}

/// 释放某个请求占用的预留；返回是否命中当前窗口的在途/待合并槽位。
pub(super) fn release_window_request(
    state: &mut WindowPagingState,
    request_id: &str,
) -> Option<usize> {
    let in_flight = state
        .in_flight
        .clone()
        .filter(|in_flight| in_flight.context.request_id == request_id);
    let pending = state
        .pending_merge
        .clone()
        .filter(|pending| pending.context.request_id == request_id);
    if in_flight.is_none() && pending.is_none() {
        return None;
    }
    let released = in_flight
        .iter()
        .chain(pending.iter())
        .map(|request| request.reservation.bytes)
        .sum();
    if in_flight.is_some() {
        state.in_flight = None;
    }
    if pending.is_some() {
        state.pending_merge = None;
    }
    state.reserved_bytes = state.reserved_bytes.saturating_sub(released);
    Some(released)
}

/// 桥接接纳并发布窗口页后登记待确认的历史完成（仍由发布后结算触发完成）。
pub(crate) fn note_window_history_completion(session_id: &str, epoch: u64) -> bool {
    if session_id.is_empty() || atoms::BRIDGE_RESET_COUNTER.get() != epoch {
        return false;
    }
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    if state.session_id != session_id {
        return false;
    }
    state.pending_history_completion = Some((session_id.to_owned(), epoch));
    true
}

/// 发布结束后取出完成标记；会话边界重置会随之丢弃陈旧标记。
pub(crate) fn take_window_history_completion() -> Option<(String, u64)> {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    handle.write().pending_history_completion.take()
}

/// 桥接丢弃了某请求的页事件（例如会话已切换）：事件不会再进入合并路径，
/// 必须归还预留，否则当前窗口的 open 会一直被 `PendingMerge` 拒绝。
pub(crate) fn abandon_window_request(request_id: &str) -> usize {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    release_window_request(&mut state, request_id).unwrap_or(0)
}

/// 请求失败/桥接拒绝：归还预留；失效错误进入 Degraded 并安排 open 重试。
pub fn fail_window_request(request_id: &str, message: impl Into<String>, invalidates: bool) {
    let message = message.into();
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    // 只结算仍属于当前窗口的请求：会话切换后旧 RPC 的失败/超时不得把
    // 新窗口置为 Degraded，也不得改写它的 `last_error`。已结算并交给桥接的
    // 最近一个请求仍算命中——桥接可能随后拒绝该页并要求 open 重试。
    // An initial open has no usable page cursor until the bridge accepts it. Retry that
    // open on the existing backoff after either transport or admission rejects its payload.
    let settled_initial_open = state.last_settled_was_initial_open
        && state.last_settled_request_id.as_deref() == Some(request_id);
    let initial_open = settled_initial_open
        || (state.read_ticket.is_none()
            && state
                .in_flight
                .iter()
                .chain(&state.pending_merge)
                .any(|page| page.context.request_id == request_id && page.context.is_open));
    let invalidates = invalidates || initial_open;
    let released = release_window_request(&mut state, request_id);
    let settled_here = state.last_settled_request_id.as_deref() == Some(request_id);
    if released.is_none() && !settled_here {
        debug!(
            request_id,
            "history_window_consumer: failure does not match any live request"
        );
        return;
    }
    if initial_open {
        if let Some(rollback) = state.pending_initial_open_rollback.take() {
            rollback.restore(&mut state);
        }
        state.last_settled_was_initial_open = false;
    }
    state.last_error = Some(message.clone());
    state.scroll_before = None;
    if invalidates {
        let attempts = match &state.status {
            WindowPagingStatus::Degraded { attempts, .. } => attempts.saturating_add(1),
            WindowPagingStatus::Ready => 1,
        };
        state.status = WindowPagingStatus::Degraded {
            reason: message,
            retry_at: Some(Instant::now() + retry_delay(attempts)),
            attempts,
        };
    }
    let reason = state.last_error.clone().unwrap_or_default();
    let session_id = state.session_id.clone();
    drop(state);
    if invalidates {
        emit_window_degraded(&session_id, &reason);
    }
}

pub(super) fn emit_window_degraded(session_id: &str, reason: &str) {
    if session_id.is_empty() {
        return;
    }
    let Some(tx) = atoms::local_event_tx() else {
        return;
    };
    let _ = tx.send(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event: AcpEventData::HistoryWindowDegraded {
            session_id: session_id.to_string(),
            reason: reason.to_string(),
        },
        active_session_id: session_id.to_string(),
    });
}

pub(super) fn retry_delay(attempts: u32) -> std::time::Duration {
    let shift = attempts.saturating_sub(1).min(5);
    let millis = RETRY_BASE_MS
        .saturating_mul(1u64 << shift)
        .min(RETRY_MAX_MS);
    std::time::Duration::from_millis(millis)
}

/// Degraded 到点后生成一次 `open(latest)` 重试；不自动退化为完整 `_peri/history/read`。
pub(crate) fn window_request_wire(
    request: &WindowConsumerRequest,
    in_flight: &WindowInFlight,
) -> Option<WindowRequest> {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let state = handle.read();
    match request {
        WindowConsumerRequest::Open {
            direction,
            limit,
            byte_budget,
            ..
        } => Some(WindowRequest::Open(WindowOpenRequest {
            anchor: WindowRequestAnchor::Latest,
            direction: *direction,
            limit: *limit,
            before_limit: None,
            after_limit: None,
            byte_budget: *byte_budget,
        })),
        WindowConsumerRequest::Page { cursor, limit, .. } => {
            let read_ticket = state.read_ticket.clone()?;
            Some(WindowRequest::Page(WindowPageRequest {
                snapshot_token: in_flight.context.identity.snapshot_token.clone(),
                read_ticket,
                cursor: cursor.clone(),
                limit: *limit,
            }))
        }
        WindowConsumerRequest::Seek {
            anchor,
            before_limit,
            after_limit,
            ..
        } => {
            let read_ticket = state.read_ticket.clone()?;
            Some(WindowRequest::Seek(WindowSeekRequest {
                snapshot_token: in_flight.context.identity.snapshot_token.clone(),
                read_ticket,
                anchor: anchor.clone(),
                before_limit: *before_limit,
                after_limit: *after_limit,
            }))
        }
    }
}

pub fn spawn_history_window_consumer(
    client: AcpTuiClient,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<WindowConsumerRequest>,
    shutdown: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let request = tokio::select! {
                _ = shutdown.cancelled() => break,
                request = rx.recv() => match request {
                    Some(request) => request,
                    None => break,
                },
            };
            let claim = claim_window_request(&request);
            let in_flight = match claim {
                WindowClaim::Granted(in_flight) => in_flight,
                WindowClaim::Merged => {
                    let handle = atoms::HISTORY_WINDOW_PAGING.state();
                    let state = handle.read();
                    match state.in_flight.clone() {
                        Some(in_flight) if in_flight.context.request_id == request.request_id() => {
                            in_flight
                        }
                        _ => continue,
                    }
                }
                other => {
                    debug!(
                        request_id = %request.request_id(),
                        "history_window_consumer: request not granted ({other:?})"
                    );
                    continue;
                }
            };
            let Some(wire) = window_request_wire(&request, &in_flight) else {
                fail_window_request(
                    &in_flight.context.request_id,
                    "window read ticket or snapshot is missing",
                    false,
                );
                continue;
            };
            let session_id = request.session_id().to_string();
            let response = peri_time::timeout(
                WINDOW_FETCH_TIMEOUT,
                client.load_history_window(&session_id, &wire),
            )
            .await;
            match response {
                Ok(Ok(raw)) => {
                    let Some(decoded) = history_paging::decode_window_page_response(&raw) else {
                        fail_window_request(
                            &in_flight.context.request_id,
                            "history window response has an unexpected shape",
                            false,
                        );
                        continue;
                    };
                    match settle_window_response(&in_flight, &decoded) {
                        WindowSettlement::Accepted(_) | WindowSettlement::AcceptedEmpty => {
                            let epoch = in_flight.context.epoch;
                            let session_ok =
                                crate::kit::atoms::ACTIVE_SESSION_ID.state().read().as_str()
                                    == session_id.as_str();
                            if session_ok && crate::kit::atoms::BRIDGE_RESET_COUNTER.get() == epoch
                            {
                                if let Some(tx) = atoms::local_event_tx() {
                                    let _ = tx.send(AcpEventWithEpoch {
                                        child_origin: None,
                                        view_epoch: epoch,
                                        event: AcpEventData::HistoryWindowPageLoaded {
                                            context: Box::new(in_flight.context.clone()),
                                            response: Box::new(decoded),
                                        },
                                        active_session_id: session_id.clone(),
                                    });
                                } else {
                                    fail_window_request(
                                        &in_flight.context.request_id,
                                        "local bridge channel is unavailable",
                                        false,
                                    );
                                }
                            } else {
                                // 边界已在结算与发送之间推进：旧页不得进入新窗口，归还预留。
                                abandon_window_request(&in_flight.context.request_id);
                            }
                        }
                        WindowSettlement::Stale | WindowSettlement::Unmatched => {
                            debug!(
                                request_id = %in_flight.context.request_id,
                                "history_window_consumer: stale response dropped"
                            );
                        }
                        WindowSettlement::ReopenRequired => {
                            warn!(
                                request_id = %in_flight.context.request_id,
                                "history_window_consumer: server requires reopen"
                            );
                        }
                    }
                }
                Ok(Err(error)) => {
                    if error.code == -32601 {
                        atoms::HISTORY_WINDOW_CAPABLE.set(false);
                    }
                    let invalidates =
                        matches!(error.code, -32011 | -32012 | -32014 | -32015 | -32601);
                    fail_window_request(
                        &in_flight.context.request_id,
                        error.to_string(),
                        invalidates,
                    );
                }
                Err(_) => {
                    fail_window_request(
                        &in_flight.context.request_id,
                        format!("history window RPC timed out after {WINDOW_FETCH_TIMEOUT:?}"),
                        false,
                    );
                }
            }
        }
    })
}

/// 失败原因里是否包含语义错误码（供测试/诊断）。
#[must_use]
pub(crate) fn is_invalidating_code(code: i32) -> bool {
    matches!(code, -32011 | -32012 | -32014 | -32015 | -32601)
}

/// Degraded 退避到点时通过滚动触发一次 open 重试（不自动完整 load）。
pub(crate) fn window_error_data(value: &Value) -> Option<String> {
    value
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
}
