//! `notifications/tasks` as an accelerator for one observed task.
//!
//! The MCP Tasks extension (SEP-2663) lets a client receive task status
//! notifications through `subscriptions/listen` by listing the task ids in the
//! filter. Peri keeps `tasks/get` as the authoritative observation and treats
//! notifications only as a wake-up: a terminal notification carries the whole
//! `DetailedTask` and can be delivered directly, while every other notification
//! just triggers one immediate `tasks/get` (the notification does not carry the
//! task's result `_meta`, and an in-flight poll may be newer).
//!
//! One subscription per task, not one subscription for the whole task set: the
//! server authorizes every accepted id before acknowledging (repository patch
//! `rmcp-3.12.0-task-subscriptions.patch`), so a single expired id inside a
//! shared stream would reject the whole listen. Resource subscriptions are
//! untouched — this module never builds or relistens a resource filter.

use std::num::NonZeroUsize;
use std::time::Duration;

use rmcp::model::DetailedTask;
use rmcp::model::ServerNotification;
use rmcp::model::SubscriptionFilter;
use rmcp::model::TaskStatus;
use rmcp::model::TaskStatusNotificationParams;
use rmcp::service::Peer;
use rmcp::service::RoleClient;
use rmcp::service::Subscription;
use rmcp::ServiceError;

/// A rejected/timed-out `subscriptions/listen` must not stall the observation
/// loop: the first status already went through `tasks/get`.
pub(super) const TASK_NOTIFY_LISTEN_TIMEOUT: Duration = Duration::from_secs(5);

/// Notification buffer for one task stream. Task status notifications are
/// idempotent full-state snapshots; a lagged receiver falls back to polling.
pub(super) const TASK_NOTIFY_CAPACITY: usize = 32;

/// Consecutive transport-level failures before this task stops trying to
/// reopen its notification stream. A notification received on a live stream
/// resets the count, so a single transport drop still reopens the stream after
/// the next `tasks/get` swaps in the reconnected peer.
pub(super) const TASK_NOTIFY_REOPEN_LIMIT: u32 = 3;

/// Outcome of opening the per-task notification stream.
pub(super) enum NotifyOpen {
    Opened(Box<Subscription>),
    /// The server does not support or accept task notifications for this id.
    /// Retrying cannot help: keep polling only.
    Rejected(String),
    /// Transport-level failure or a listen timeout (disconnected,
    /// unavailable, no answer). Retryable within [`TASK_NOTIFY_REOPEN_LIMIT`].
    Unavailable(String),
}

/// Open `subscriptions/listen` for exactly one task id.
///
/// rmcp's public `listen_with_capacity` builds the request without a `_meta`,
/// so the owner identity is not repeated here. The id was already obtained
/// through an owner-scoped `tasks/get`, and the server authorizes every
/// accepted id again before acknowledging.
pub(super) async fn open(peer: &Peer<RoleClient>, raw_task_id: &str) -> NotifyOpen {
    let filter = SubscriptionFilter::builder().task_id(raw_task_id).build();
    let opened = peri_time::timeout(
        TASK_NOTIFY_LISTEN_TIMEOUT,
        peer.listen_with_capacity(
            filter,
            NonZeroUsize::new(TASK_NOTIFY_CAPACITY).expect("non-zero capacity"),
        ),
    )
    .await;
    match opened {
        Ok(Ok(subscription)) => {
            let accepted = subscription
                .acknowledged()
                .task_ids
                .as_ref()
                .is_some_and(|ids| ids.iter().any(|id| id == raw_task_id));
            if accepted {
                NotifyOpen::Opened(Box::new(subscription))
            } else {
                NotifyOpen::Rejected(
                    "server did not accept the task id in subscriptions/listen".to_owned(),
                )
            }
        }
        Ok(Err(error)) => classify_open_error(error),
        // A listen that never answered is a transient transport state, not the
        // server declining the request: a later peer may answer promptly.
        Err(_) => NotifyOpen::Unavailable(format!(
            "subscriptions/listen did not answer within {}s",
            TASK_NOTIFY_LISTEN_TIMEOUT.as_secs()
        )),
    }
}

fn classify_open_error(error: ServiceError) -> NotifyOpen {
    match error {
        // A protocol error is the server's answer: no tasks capability, no
        // `subscriptions/listen`, or an unauthorized task id.
        ServiceError::McpError(error) => {
            NotifyOpen::Rejected(format!("server rejected task notifications: {error}"))
        }
        // No answer within the request deadline is retryable, unlike an
        // explicit rejection.
        ServiceError::Timeout { .. } => {
            NotifyOpen::Unavailable("subscriptions/listen timed out".to_owned())
        }
        other => NotifyOpen::Unavailable(format!("task notification stream unavailable: {other}")),
    }
}

/// What one `notifications/tasks` message means for the observation loop.
pub(super) enum NotifyDecision {
    /// Stale or unrelated notification; nothing to do.
    Ignore,
    /// The task may have moved: run one `tasks/get` now instead of waiting for
    /// the poll delay.
    PollNow,
    /// A terminal snapshot for a non-monitor task that the loop has not settled
    /// yet. The notification carries the whole `DetailedTask`, so it is
    /// delivered without a second `tasks/get`.
    Terminal(Box<DetailedTask>),
}

/// Classify one task status notification.
///
/// The notification is only an accelerator: an id that does not match this
/// observation is ignored, a duplicate `(status, lastUpdatedAt)` pair is
/// ignored, and a terminal snapshot is only trusted for a non-monitor task
/// without a known terminal state. Monitor tasks always re-read through
/// `tasks/get` because the terminal reminder needs the alert projection from
/// `_meta`, which the notification does not carry.
pub(super) fn classify(
    params: &TaskStatusNotificationParams,
    raw_task_id: &str,
    is_monitor: bool,
    known_terminal: bool,
    last_notification: &mut Option<(TaskStatus, String)>,
) -> NotifyDecision {
    let task = &params.task;
    if task.task.task_id != raw_task_id {
        return NotifyDecision::Ignore;
    }
    let marker = (task.status(), task.task.last_updated_at.clone());
    if last_notification.as_ref() == Some(&marker) {
        return NotifyDecision::Ignore;
    }
    *last_notification = Some(marker);
    if task.status().is_terminal() && !is_monitor && !known_terminal {
        return NotifyDecision::Terminal(Box::new(task.clone()));
    }
    NotifyDecision::PollNow
}

/// Coalesce notification-triggered reads while `tasks/get` is backing off.
///
/// The loop computed an exponential retry delay after status errors; letting a
/// nonterminal notification break that wait would turn a chatty server into a
/// notification-rate retry stream. Terminal snapshots stay direct.
pub(super) fn coalesce(decision: NotifyDecision, consecutive_errors: u32) -> NotifyDecision {
    match decision {
        NotifyDecision::PollNow if consecutive_errors > 0 => NotifyDecision::Ignore,
        other => other,
    }
}

/// One wake-up of the observation loop while a notification stream is open.
pub(super) enum TaskWakeup {
    /// The poll delay elapsed.
    Timer,
    /// A `notifications/tasks` message for the subscribed id.
    Notification(Box<TaskStatusNotificationParams>),
    /// The stream ended (transport reconnect, lag, stream cancel). The caller
    /// reopens it after the next observation.
    Ended,
}

/// Wait for the poll timer or the next notification.
///
/// The subscription is dropped when the stream ends: rmcp routes a notification
/// outside the acknowledged filter to the errant stream only (`cancel_as_abrupt`
/// ends that stream), so every end is handled by reopening, never by trusting
/// the old handle.
pub(super) async fn wait(subscription: &mut Option<Subscription>, delay: Duration) -> TaskWakeup {
    let Some(stream) = subscription.as_mut() else {
        peri_time::sleep(delay).await;
        return TaskWakeup::Timer;
    };
    let wakeup = tokio::select! {
        _ = peri_time::sleep(delay) => TaskWakeup::Timer,
        notification = stream.next() => match notification {
            Ok(Some(notification)) => match notification {
                ServerNotification::TaskStatusNotification(status) => {
                    TaskWakeup::Notification(Box::new(status.params))
                }
                // Other notification kinds are never accepted by a filter that
                // only lists a task id; rmcp ends the stream instead.
                _ => TaskWakeup::Ended,
            },
            Ok(None) | Err(_) => TaskWakeup::Ended,
        },
    };
    if matches!(wakeup, TaskWakeup::Ended) {
        *subscription = None;
    }
    wakeup
}

#[cfg(test)]
#[path = "task_notifications_test.rs"]
mod tests;
