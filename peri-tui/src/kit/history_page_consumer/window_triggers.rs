//! S5.4/S5.6 窗口请求触发：before/after/gap 与 Degraded open 重试。
//!
//! 与请求状态机共用同一单在途/单待合并账本；触发只负责判定与入队。

use std::time::Instant;

use tracing::debug;

use super::WINDOW_DEFAULT_BYTE_BUDGET;
use super::WINDOW_PAGE_LIMIT;
use super::WindowClaim;
use super::WindowConsumerRequest;
use super::WindowDirection;
use super::WindowPageCursor;
use super::WindowPagingStatus;
use super::atoms;
use super::history_paging;

use crate::kit::history_paging::WindowGapRequest;
use crate::kit::history_window::GapSeekDirection;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OlderTrigger {
    Automatic,
    UpwardScroll,
    Prefetch,
    /// A rendered view is empty and has no scroll gesture to retry loading. The caller
    /// pages older history until it can render something; in-flight/pending guards still
    /// serialize requests, and `before_cursor` still bounds the walk.
    FillEmptyView,
}

pub fn request_window_older_page_if_due() -> bool {
    request_window_older_page(OlderTrigger::Automatic)
}

pub(crate) fn request_window_older_page_on_scroll() -> bool {
    request_window_older_page(OlderTrigger::UpwardScroll)
}

pub(crate) fn request_window_older_page_for_fill() -> bool {
    request_window_older_page(OlderTrigger::FillEmptyView)
}

pub(crate) fn prefetch_window_older_page_if_due() -> bool {
    atoms::HISTORY_WINDOW_STATS.get().can_prefetch
        && request_window_older_page(OlderTrigger::Prefetch)
}

/// Only a published, visible prepend to the outer edge permits the next deliberate scroll
/// to skip its cooldown. Empty, fully hidden and duplicate pages never advance the epoch.
pub(super) fn published_before_cursor(
    pending: &super::WindowInFlight,
    before: Option<&String>,
) -> Option<String> {
    let super::WindowInFlightKind::Page {
        cursor: WindowPageCursor::Before(previous),
        ..
    } = &pending.kind
    else {
        return None;
    };
    let published = atoms::TRANSCRIPT_PUBLICATION.get().prepend_epoch;
    if pending.context.gap.is_none()
        && published != pending.prepend_epoch_at_claim
        && published == atoms::HISTORY_PREPEND_EPOCH.get()
    {
        before.filter(|next| *next != previous).cloned()
    } else {
        None
    }
}

fn request_window_older_page(trigger: OlderTrigger) -> bool {
    if !super::window_path_enabled() {
        return false;
    }
    let request = {
        let handle = atoms::HISTORY_WINDOW_PAGING.state();
        let mut state = handle.write();
        if state.is_degraded() {
            drop(state);
            return trigger != OlderTrigger::Prefetch && request_window_retry_if_due();
        }
        if state.in_flight.is_some() || state.pending_merge.is_some() {
            return false;
        }
        let Some(cursor) = state.before_cursor.as_ref() else {
            return false;
        };
        let continued_scroll =
            trigger != OlderTrigger::Automatic && state.scroll_before.as_ref() == Some(cursor);
        if trigger != OlderTrigger::FillEmptyView
            && !continued_scroll
            && state
                .last_request_at
                .is_some_and(|last| last.elapsed() < std::time::Duration::from_millis(250))
        {
            return false;
        }
        let cursor = WindowPageCursor::Before(cursor.clone());
        let Some(request) =
            super::window_consumer::build_page_request(&mut state, None, cursor, WINDOW_PAGE_LIMIT)
        else {
            return false;
        };
        if !matches!(
            super::window_consumer::claim_request(&mut state, &request),
            WindowClaim::Granted(_)
        ) {
            return false;
        }
        request
    };
    let request_id = request.request_id().to_string();
    let sent = atoms::HISTORY_WINDOW_TX
        .get()
        .is_some_and(|tx| tx.send(request).is_ok());
    if !sent {
        super::fail_window_request(&request_id, "history window channel is unavailable", false);
    }
    sent
}

pub fn request_window_newer_page_if_due() -> bool {
    if !super::window_path_enabled() {
        return false;
    }
    let cursor = {
        let handle = atoms::HISTORY_WINDOW_PAGING.state();
        let state = handle.read();
        if state.is_degraded()
            || state.newer_exhausted
            || state.in_flight.is_some()
            || state.pending_merge.is_some()
        {
            return false;
        }
        if state
            .last_request_at
            .is_some_and(|last| last.elapsed() < std::time::Duration::from_millis(250))
        {
            return false;
        }
        let Some(cursor) = state.after_cursor.clone() else {
            return false;
        };
        cursor
    };
    let Some(request) =
        super::build_window_page_request(WindowPageCursor::After(cursor), WINDOW_PAGE_LIMIT)
    else {
        return false;
    };
    let request_id = request.request_id().to_string();
    match super::claim_window_request(&request) {
        WindowClaim::Granted(_) => {
            let sent = atoms::HISTORY_WINDOW_TX
                .get()
                .is_some_and(|tx| tx.send(request).is_ok());
            if !sent {
                super::fail_window_request(
                    &request_id,
                    "history window channel is unavailable",
                    false,
                );
            }
            sent
        }
        WindowClaim::Merged => false,
        WindowClaim::Disabled => false,
        WindowClaim::Rejected(rejection) => {
            debug!(
                request_id = %request_id,
                "history_window_consumer: newer page trigger rejected ({rejection:?})"
            );
            false
        }
    }
}

pub fn build_window_gap_request(
    window: &crate::kit::history_window::HistoryWindow,
) -> Option<WindowConsumerRequest> {
    match history_paging::window_gap_recovery(window)? {
        WindowGapRequest::Page { gap_id, cursor } => {
            super::build_window_page_request_for_gap(Some(gap_id), cursor, WINDOW_PAGE_LIMIT)
        }
        WindowGapRequest::Seek { gap_id, anchor } => super::build_window_seek_request_for_gap(
            Some(gap_id),
            anchor,
            WINDOW_PAGE_LIMIT,
            WINDOW_PAGE_LIMIT,
        ),
    }
}

/// 视口落在 gap（`WINDOW_VIEWPORT.anchor == None`）时的重读触发。
///
/// `direction` 来自本次滚动的落地方向：向上（更早）消费 `Page(Before)`，向下
/// （更晚）消费 `Page(After)`；`None`（方向未知）接受任一候选。seek 目标同时
/// 覆盖两侧。发送成功后只移除被消费的候选，另一方向留待反向滚动。
pub fn request_window_gap_if_due(direction: Option<GapSeekDirection>) -> bool {
    if !super::window_path_enabled() {
        return false;
    }
    let gap = {
        let handle = atoms::WINDOW_GAP_REQUEST.state();
        let requests = handle.read();
        let Some(gap) = requests
            .iter()
            .find(|request| request.matches_direction(direction))
            .cloned()
        else {
            return false;
        };
        gap
    };
    let request = match &gap {
        WindowGapRequest::Page { gap_id, cursor } => super::build_window_page_request_for_gap(
            Some(*gap_id),
            cursor.clone(),
            WINDOW_PAGE_LIMIT,
        ),
        WindowGapRequest::Seek { gap_id, anchor } => super::build_window_seek_request_for_gap(
            Some(*gap_id),
            anchor.clone(),
            WINDOW_PAGE_LIMIT,
            WINDOW_PAGE_LIMIT,
        ),
    };
    let Some(request) = request else {
        return false;
    };
    let request_id = request.request_id().to_string();
    match super::claim_window_request(&request) {
        WindowClaim::Granted(_) => {
            let sent = atoms::HISTORY_WINDOW_TX
                .get()
                .is_some_and(|tx| tx.send(request).is_ok());
            if sent {
                let handle = atoms::WINDOW_GAP_REQUEST.state();
                handle.write().retain(|candidate| candidate != &gap);
            } else {
                super::fail_window_request(
                    &request_id,
                    "history window gap channel unavailable",
                    false,
                );
            }
            sent
        }
        _ => false,
    }
}

pub fn enqueue_window_gap_request(window: &crate::kit::history_window::HistoryWindow) -> bool {
    let Some(request) = build_window_gap_request(window) else {
        return false;
    };
    atoms::HISTORY_WINDOW_TX
        .get()
        .is_some_and(|tx| tx.send(request).is_ok())
}

pub fn retry_window_open_if_due(now: Instant) -> Option<WindowConsumerRequest> {
    if !super::window_path_enabled() {
        return None;
    }
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut state = handle.write();
    if state.in_flight.is_some() || state.pending_merge.is_some() {
        return None;
    }
    let retry_at = match &state.status {
        WindowPagingStatus::Degraded {
            retry_at: Some(retry_at),
            ..
        } => *retry_at,
        _ => return None,
    };
    if now < retry_at {
        return None;
    }
    let request_id = super::next_request_id(&mut state);
    Some(WindowConsumerRequest::Open {
        request_id,
        session_id: state.session_id.clone(),
        direction: WindowDirection::Before,
        limit: WINDOW_PAGE_LIMIT,
        byte_budget: WINDOW_DEFAULT_BYTE_BUDGET,
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
    })
}

pub fn request_window_retry_if_due() -> bool {
    let Some(request) = retry_window_open_if_due(Instant::now()) else {
        return false;
    };
    let request_id = request.request_id().to_string();
    match super::claim_window_request(&request) {
        WindowClaim::Granted(_) => {
            let sent = atoms::HISTORY_WINDOW_TX
                .get()
                .is_some_and(|tx| tx.send(request).is_ok());
            if !sent {
                super::fail_window_request(
                    &request_id,
                    "history window retry channel unavailable",
                    false,
                );
            }
            sent
        }
        _ => false,
    }
}
