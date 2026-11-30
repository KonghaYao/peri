use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use peri_acp_types::event::BackgroundTaskResult;
use peri_acp_types::monitor;
use peri_acp_types::tasks::TaskManager;
use peri_acp_types::tasks::TaskRegistrationTicket;
use rmcp::model::DetailedTask;
use rmcp::model::GetTaskParams;
use rmcp::model::MetaObject;
use rmcp::model::TaskPayload;
use rmcp::model::TaskStatus;
use rmcp::service::Peer;
use rmcp::service::RoleClient;
use rmcp::service::Subscription;

use super::task_input::TaskInputState;
use super::task_input::TaskInteraction;
use super::task_notifications;
use super::task_notifications::NotifyDecision;
use super::task_notifications::NotifyOpen;
use super::task_notifications::TaskWakeup;
use super::task_notifications::TASK_NOTIFY_REOPEN_LIMIT;
use super::task_poll::lost_budget_exceeded;
use super::task_poll::next_poll_delay;
use crate::mcp::client::monitor_alert;
use crate::mcp::client::monitor_alert::MonitorAlertAction;
use crate::mcp::client::monitor_alert::MonitorAlertState;
use crate::mcp::client::monitor_identity;
use crate::mcp::client::McpClientPool;
use crate::mcp::task_scope::TaskAdmissionError;

/// One `tasks/get` observation: the protocol task plus its result metadata.
///
/// The metadata is retained with the terminal cache so a terminal retry keeps
/// the final alert projection instead of re-fetching it.
#[derive(Clone)]
pub(super) struct ObservedTask {
    pub(super) task: DetailedTask,
    pub(super) meta: Option<MetaObject>,
}

/// One settlement budget shared by every external task owned by a closing
/// session. Per-task waits consume the remaining budget; they never add up.
pub(super) const EXTERNAL_TASK_CLOSE_BUDGET: Duration = Duration::from_secs(20);

/// One task-owned interaction in flight while the observation loop keeps
/// running.
///
/// The prompt and its `tasks/update` run off the loop so a terminal snapshot is
/// still read while the user is deciding. The answer bookkeeping travels with
/// the task and is restored when it finishes.
struct InFlightInput {
    handle: tokio::task::JoinHandle<(TaskInputState, Option<String>)>,
}

/// Terminal delivery is retried on its own fixed cadence: the cached snapshot
/// is already final, so the server-suggested polling interval no longer
/// applies.
const TERMINAL_RETRY_INTERVAL: Duration = Duration::from_secs(2);

impl McpClientPool {
    /// Cancel every external task the session TaskManager knows about and wait
    /// for their processes to settle.
    ///
    /// There is no snapshot/close barrier: unused owner state cannot be
    /// discovered, and a session only owns the tasks its runtime registered.
    pub async fn cancel_session_external_tasks(&self, session_id: &str) -> Result<(), String> {
        let manager = self.session_bindings.read().manager(session_id);
        let Some(manager) = manager else {
            return Ok(());
        };
        let mut failures = Vec::new();
        let deadline = peri_time::monotonic_now() + EXTERNAL_TASK_CLOSE_BUDGET;
        for task_id in manager.external_task_ids() {
            let remaining = deadline.saturating_duration_since(peri_time::monotonic_now());
            if remaining.is_zero() {
                failures.push(format!("{task_id}: cancellation budget exhausted"));
                continue;
            }
            match peri_time::timeout(remaining, manager.cancel_async(&task_id)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => failures.push(format!("{task_id}: {err}")),
                Err(_) => failures.push(format!("{task_id}: cancellation timed out")),
            }
        }
        while manager.has_unsettled_external() {
            let remaining = deadline.saturating_duration_since(peri_time::monotonic_now());
            if remaining.is_zero() {
                failures.push("external task close incomplete".into());
                break;
            }
            peri_time::sleep(remaining.min(Duration::from_millis(200))).await;
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }
}

/// Everything one managed external task needs at observation admission time.
pub(crate) struct ManagedTaskSubscription {
    pub(crate) server: String,
    pub(crate) session_id: String,
    pub(crate) raw_task_id: String,
    pub(crate) ticket: TaskRegistrationTicket,
    pub(crate) owner_scoped: bool,
    pub(crate) is_workspace_shell: bool,
    pub(crate) initial_peer: Peer<RoleClient>,
    /// Interaction ownership of the task. Only a task created by a host tool
    /// call has one; recovery-adopted tasks observe without answering
    /// `input_required` on their own.
    pub(crate) interaction: Option<TaskInteraction>,
}

impl McpClientPool {
    pub(crate) fn spawn_managed_task_subscription(
        self: &Arc<Self>,
        subscription: ManagedTaskSubscription,
    ) -> Result<(), TaskAdmissionError> {
        let ManagedTaskSubscription {
            server,
            session_id,
            raw_task_id,
            ticket,
            owner_scoped,
            is_workspace_shell,
            initial_peer,
            interaction,
        } = subscription;
        let task_id = ticket.task_id().to_owned();
        let weak_pool = Arc::downgrade(self);
        let manager = self.session_bindings.read().manager(&session_id);
        let key = crate::mcp::McpTaskKey::TaskStatus {
            server: server.clone(),
            task_id: task_id.clone(),
        };
        self.task_spawner.spawn(key, async move {
            let mut peer = initial_peer;
            let mut known_terminal: Option<ObservedTask> = None;
            let mut terminal_delivery_failures: usize = 0;
            let mut monitor_alerts = MonitorAlertState::default();
            let mut monitor_meta_warned = false;
            let mut terminal_note: Option<String> = None;
            // A terminal `notifications/tasks` snapshot is delivered without a
            // second `tasks/get`.
            let mut pending_terminal: Option<DetailedTask> = None;
            let mut input_state = TaskInputState::default();
            let mut in_flight_input: Option<InFlightInput> = None;
            // Any loop exit closes a still-open prompt: the observer is its
            // only owner, and session shutdown must not leave a form waiting.
            let _prompt_guard = interaction.as_ref().map(TaskInteraction::close_on_drop);
            let mut warned_without_interaction = false;
            // Wall-clock start of an unobservable owner; any success clears it.
            let mut lost_since: Option<Instant> = None;
            let mut consecutive_errors: u32 = 0;
            let mut poll_interval_ms: Option<u64> = None;
            // `tasks/get` remains authoritative; the per-task stream only wakes
            // the loop earlier.
            let mut notifications: Option<Subscription> = None;
            let mut observed_once = false;
            let mut notify_unsupported = false;
            let mut notify_open_failures: u32 = 0;
            let mut notify_dead_streams: u32 = 0;
            let mut last_notification: Option<(TaskStatus, String)> = None;
            loop {
                let Some(pool) = weak_pool.upgrade() else {
                    break;
                };
                let Some(manager) = manager.as_ref() else {
                    break;
                };
                if in_flight_input
                    .as_ref()
                    .is_some_and(|flight| flight.handle.is_finished())
                {
                    let flight = in_flight_input.take().expect("finished input answer");
                    match flight.handle.await {
                        Ok((restored, warning)) => {
                            input_state = restored;
                            if let Some(reason) = warning {
                                tracing::warn!(server = %server, session_id = %session_id,
                                    task_id = %raw_task_id, %reason,
                                    "MCP task input request left outstanding; the task stays unsettled");
                            }
                        }
                        Err(error) => {
                            tracing::warn!(server = %server, session_id = %session_id,
                                task_id = %raw_task_id, %error,
                                "MCP task input answer ended without returning its state");
                        }
                    }
                }
                let observed = if let Some(task) = pending_terminal.take() {
                    Ok(ObservedTask { task, meta: None })
                } else if let Some(cached) = known_terminal.as_ref() {
                    Ok(cached.clone())
                } else {
                    let mut params = GetTaskParams::new(&raw_task_id);
                    if owner_scoped {
                        params.meta = pool.task_owner_meta_for(&server, &session_id);
                    }
                    peer.get_task(params).await.map(|snapshot| ObservedTask {
                        task: snapshot.task,
                        meta: snapshot.meta,
                    })
                };
                match observed {
                    Ok(observed) if observed.task.status().is_terminal() => {
                        // The terminal snapshot proves no answer can be
                        // accepted: withdraw the open prompt through the
                        // broker's cancellation path and settle without
                        // waiting for the user.
                        if let Some(interaction) = interaction.as_ref() {
                            interaction.cancel_prompt();
                        }
                        // A terminal task wakes its initiator exactly once.
                        // Hits without an earlier alert reminder are merged
                        // into that reminder, so the terminal round never
                        // pushes a second alert. The note is cached with the
                        // terminal observation: a settlement retry reuses the
                        // same terminal delivery id and body.
                        let note = if known_terminal.is_some() {
                            terminal_note.clone()
                        } else {
                            let note = pool.consume_monitor_terminal_alert(
                                &session_id,
                                &server,
                                &raw_task_id,
                                observed.meta.as_ref(),
                                &mut monitor_alerts,
                                &mut monitor_meta_warned,
                            );
                            terminal_note = note.clone();
                            note
                        };
                        known_terminal = Some(observed.clone());
                        let transition_id = format!("{raw_task_id}:terminal");
                        let result = pool
                            .deliver_managed_task_status(
                                &server,
                                &ticket,
                                &transition_id,
                                &observed.task,
                                is_workspace_shell,
                                note.as_deref(),
                                manager.as_ref(),
                            )
                            .await;
                        if let Err(error) = result {
                            terminal_delivery_failures =
                                terminal_delivery_failures.saturating_add(1);
                            tracing::warn!(server = %server, session_id = %session_id,
                                task_id = %raw_task_id, terminal_delivery_failures, %error,
                                "MCP task terminal delivery pending reconciliation");
                        } else {
                            break;
                        }
                    }
                    Ok(observed) => {
                        // Any observable state proves the owner is alive.
                        consecutive_errors = 0;
                        lost_since = None;
                        observed_once = true;
                        poll_interval_ms = observed.task.task.poll_interval_ms;
                        pool.observe_monitor_alert(
                            &session_id,
                            &server,
                            &raw_task_id,
                            observed.meta.as_ref(),
                            &mut monitor_alerts,
                            &mut monitor_meta_warned,
                        )
                        .await;
                        manager.mark_external_running(&task_id);
                        if let TaskPayload::InputRequired { input_requests } = &observed.task.payload {
                            match interaction.as_ref() {
                                Some(interaction) => {
                                    // One task-owned interaction at a time: the
                                    // answer runs beside the observation loop so
                                    // a terminal snapshot is still read while
                                    // the user is deciding.
                                    if in_flight_input.is_none()
                                        && input_state.has_pending_work(input_requests)
                                    {
                                        let meta = owner_scoped
                                            .then(|| pool.task_owner_meta_for(&server, &session_id))
                                            .flatten();
                                        let task_interaction = interaction.clone();
                                        let answer_peer = peer.clone();
                                        let answer_task_id = raw_task_id.clone();
                                        let answer_requests = input_requests.clone();
                                        let mut answer_state = std::mem::take(&mut input_state);
                                        in_flight_input = Some(InFlightInput {
                                            handle: tokio::spawn(async move {
                                                let warning = task_interaction
                                                    .answer(
                                                        &answer_peer,
                                                        &answer_task_id,
                                                        meta,
                                                        &answer_requests,
                                                        &mut answer_state,
                                                    )
                                                    .await;
                                                (answer_state, warning)
                                            }),
                                        });
                                    }
                                }
                                None => {
                                    // Never fabricate an answer: an observer
                                    // without interaction ownership reports
                                    // once and keeps polling.
                                    if !warned_without_interaction {
                                        warned_without_interaction = true;
                                        tracing::warn!(server = %server, session_id = %session_id,
                                            task_id = %raw_task_id,
                                            "MCP task requires input but this observer has no \
                                             interaction owner; leaving the request unanswered");
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => {
                        manager.mark_external_lost(&task_id);
                        let transport_closed = peer.is_transport_closed();
                        if monitor_identity::monitor_owner_lost(
                            pool.is_monitor_server(&server),
                            transport_closed,
                            &error,
                        ) {
                            // The in-process monitor keeps tasks and transport in
                            // one state: a closed transport or an unknown task
                            // can never become observable again.
                            let reason = if transport_closed {
                                "monitor transport closed".to_owned()
                            } else {
                                format!("monitor task is unknown to its owner: {error}")
                            };
                            match manager.abandon_external(&ticket, &reason).await {
                                Ok(true) => break,
                                Ok(false) => {
                                    tracing::warn!(server = %server, session_id = %session_id,
                                        task_id = %raw_task_id, reason,
                                        "MCP task abandon not yet committed");
                                }
                                Err(abandon_error) => {
                                    tracing::warn!(server = %server, session_id = %session_id,
                                        task_id = %raw_task_id, reason, %abandon_error,
                                        "MCP task abandon pending reconciliation");
                                }
                            }
                        } else {
                            consecutive_errors = consecutive_errors.saturating_add(1);
                            let since = *lost_since.get_or_insert_with(Instant::now);
                            if lost_budget_exceeded(since, Instant::now()) {
                                let attempts = consecutive_errors;
                                match manager
                                    .abandon_external(
                                        &ticket,
                                        &format!("task status unavailable: {error}"),
                                    )
                                    .await
                                {
                                    Ok(true) => break,
                                    Ok(false) => {
                                        tracing::warn!(server = %server, session_id = %session_id,
                                            task_id = %raw_task_id, attempts,
                                            "MCP task abandon not yet committed");
                                    }
                                    Err(abandon_error) => {
                                        tracing::warn!(server = %server, session_id = %session_id,
                                            task_id = %raw_task_id, attempts,
                                            %abandon_error, "MCP task abandon pending reconciliation");
                                    }
                                }
                            }
                        }
                        tracing::warn!(server = %server, session_id = %session_id,
                            task_id = %raw_task_id, consecutive_errors, %error,
                            "MCP task status unavailable; retrying");
                    }
                }
                if observed_once
                    && notifications.is_none()
                    && !notify_unsupported
                    && notify_open_failures < TASK_NOTIFY_REOPEN_LIMIT
                    && known_terminal.is_none()
                {
                    match task_notifications::open(&peer, &raw_task_id).await {
                        NotifyOpen::Opened(stream) => {
                            notifications = Some(*stream);
                            notify_open_failures = 0;
                        }
                        NotifyOpen::Rejected(reason) => {
                            // The server answered: retrying the same request
                            // cannot succeed. Polling is complete on its own.
                            notify_unsupported = true;
                            tracing::debug!(server = %server, session_id = %session_id,
                                task_id = %raw_task_id, reason,
                                "task status notifications unavailable; polling only");
                        }
                        NotifyOpen::Unavailable(reason) => {
                            notify_open_failures = notify_open_failures.saturating_add(1);
                            tracing::debug!(server = %server, session_id = %session_id,
                                task_id = %raw_task_id, notify_open_failures, reason,
                                "task status notification stream not established");
                        }
                    }
                }
                let is_monitor = pool.is_monitor_server(&server);
                drop(pool);
                // A terminal retry keeps its own fixed cadence: the cached
                // snapshot is already the final state.
                let delay = if known_terminal.is_some() {
                    TERMINAL_RETRY_INTERVAL
                } else {
                    next_poll_delay(poll_interval_ms, consecutive_errors)
                };
                // Stay inside this wait until the deadline or a notification
                // that wakes the next observation. A stale/duplicate
                // notification only consumes its own processing: the poll
                // deadline is not restarted, so a chatty server cannot postpone
                // the next authoritative `tasks/get`.
                let deadline = peri_time::monotonic_now() + delay;
                loop {
                    let remaining =
                        deadline.saturating_duration_since(peri_time::monotonic_now());
                    match task_notifications::wait(&mut notifications, remaining).await {
                        TaskWakeup::Timer => break,
                        TaskWakeup::Ended => {
                            // A stream that ends without delivering degrades to
                            // polling after repeated attempts; a reconnect still
                            // rebuilds it on the next round.
                            notify_dead_streams = notify_dead_streams.saturating_add(1);
                            if notify_dead_streams >= TASK_NOTIFY_REOPEN_LIMIT {
                                notify_unsupported = true;
                                tracing::debug!(server = %server, session_id = %session_id,
                                    task_id = %raw_task_id, notify_dead_streams,
                                    "task status notifications ended repeatedly; polling only");
                            }
                            break;
                        }
                        TaskWakeup::Notification(params) => {
                            notify_dead_streams = 0;
                            match task_notifications::coalesce(
                                task_notifications::classify(
                                    &params,
                                    &raw_task_id,
                                    is_monitor,
                                    known_terminal.is_some(),
                                    &mut last_notification,
                                ),
                                consecutive_errors,
                            ) {
                                NotifyDecision::Ignore => continue,
                                NotifyDecision::PollNow => break,
                                NotifyDecision::Terminal(task) => {
                                    pending_terminal = Some(*task);
                                    break;
                                }
                            }
                        }
                    }
                }
                if let Some(pool) = weak_pool.upgrade() {
                    // Task servers are named by capability (`monitor`); the v5
                    // single-exit connection is keyed by `peri`. Resolve the
                    // actual connection so a reconnect swaps the peer.
                    let connection = pool
                        .capability_server_name(&server)
                        .unwrap_or_else(|| server.clone());
                    if let Some(next) = pool
                        .clients
                        .read()
                        .get(&connection)
                        .and_then(|client| client.peer.clone())
                    {
                        peer = next;
                    }
                }
            }
        })
    }

    /// Apply one running-task monitor alert observation to the per-task
    /// delivery state.
    ///
    /// A missing or malformed `tasks/get` projection warns once per task, since
    /// the observation cannot be turned into a delivery. That is the whole
    /// failure mode: the caller settles terminal tasks regardless, so a server
    /// that merely matches the monitor identity by name can never keep a task
    /// unsettled. Non-terminal observations are retried by the next poll, which
    /// keeps the processed count untouched.
    pub(super) async fn observe_monitor_alert(
        &self,
        session_id: &str,
        server: &str,
        raw_task_id: &str,
        meta: Option<&MetaObject>,
        state: &mut MonitorAlertState,
        warned_meta: &mut bool,
    ) {
        if !self.is_monitor_server(server) {
            return;
        }
        let meta = match monitor_alert::parse_monitor_meta(meta) {
            Ok(meta) => meta,
            Err(reason) => {
                if !*warned_meta {
                    *warned_meta = true;
                    tracing::warn!(
                        server = %server,
                        session_id = %session_id,
                        task_id = %raw_task_id,
                        reason,
                        "monitor alert projection unavailable; skipping reminder delivery"
                    );
                }
                return;
            }
        };
        let now = Instant::now();
        let has_inbox = self.owner_online(session_id);
        match state.decide(meta.alert_matched, now, has_inbox) {
            MonitorAlertAction::Nothing => {}
            MonitorAlertAction::Send { hits } => {
                monitor_alert::push_monitor_alert(self, session_id, raw_task_id, &meta, hits).await;
            }
            MonitorAlertAction::DropOffline { hits } => {
                tracing::warn!(
                    server = %server,
                    session_id = %session_id,
                    task_id = %raw_task_id,
                    hits,
                    "monitor alert dropped: initiating session has no inbox"
                );
            }
            MonitorAlertAction::Suppressed => {
                tracing::debug!(
                    server = %server,
                    session_id = %session_id,
                    task_id = %raw_task_id,
                    hits = meta.alert_matched,
                    "monitor alert suppressed by the merge window"
                );
            }
        }
    }

    /// Build the alert summary merged into a terminal monitor reminder.
    ///
    /// The terminal reminder is the only wake for a finished task, so the
    /// unreported count is consumed here rather than delivered as a second
    /// alert. A missing or malformed projection only drops the counts (warned
    /// once per task); settlement never depends on the projection. Non-monitor
    /// servers return `None` without parsing.
    pub(super) fn consume_monitor_terminal_alert(
        &self,
        session_id: &str,
        server: &str,
        raw_task_id: &str,
        meta: Option<&MetaObject>,
        state: &mut MonitorAlertState,
        warned_meta: &mut bool,
    ) -> Option<String> {
        if !self.is_monitor_server(server) {
            return None;
        }
        let meta = match monitor_alert::parse_monitor_meta(meta) {
            Ok(meta) => meta,
            Err(reason) => {
                if !*warned_meta {
                    *warned_meta = true;
                    tracing::warn!(
                        server = %server,
                        session_id = %session_id,
                        task_id = %raw_task_id,
                        reason,
                        "monitor alert projection unavailable; terminal reminder omits alert counts"
                    );
                }
                return None;
            }
        };
        let unreported = state.take_unreported(meta.alert_matched);
        monitor::monitor_terminal_alert_note(
            raw_task_id,
            meta.alert_matched,
            unreported,
            meta.last_alert_seq,
            meta.label.as_deref(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn deliver_managed_task_status(
        &self,
        server: &str,
        ticket: &TaskRegistrationTicket,
        transition_id: &str,
        task: &DetailedTask,
        is_workspace_shell: bool,
        terminal_note: Option<&str>,
        manager: &dyn TaskManager,
    ) -> Result<(), String> {
        let task_id = ticket.task_id();
        let mut result = Self::map_task_result(server, task_id, task, is_workspace_shell);
        if let Some(note) = terminal_note {
            // The note carries alert counts merged into this same terminal
            // wake; a blank line keeps the result statement distinct.
            result.output = format!("{}\n\n{note}", result.output);
        }
        if manager
            .settle_external(ticket, transition_id, result)
            .await?
            || ticket.is_settled()
        {
            Ok(())
        } else {
            Err(format!(
                "MCP task {task_id} terminal settlement is unconfirmed"
            ))
        }
    }

    pub(super) fn map_task_result(
        server: &str,
        task_id: &str,
        task: &DetailedTask,
        is_workspace_shell: bool,
    ) -> BackgroundTaskResult {
        let shell_result = if is_workspace_shell {
            match &task.payload {
                TaskPayload::Completed { result } => {
                    result.get("structuredContent").and_then(|value| {
                        serde_json::from_value::<BackgroundTaskResult>(value.clone()).ok()
                    })
                }
                _ => None,
            }
        } else {
            None
        };
        let status = format!("{:?}", task.status());
        let output = match &task.payload {
            TaskPayload::Completed { result } => result
                .get("content")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            TaskPayload::Failed { error } => error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Task failed")
                .to_owned(),
            _ => task.task.status_message.clone().unwrap_or_default(),
        };
        let result = shell_result.unwrap_or_else(|| BackgroundTaskResult {
            task_id: task_id.to_owned(),
            agent_name: "mcp".into(),
            prompt_summary: server.to_owned(),
            success: matches!(task.payload, TaskPayload::Completed { .. }),
            output: format!(
                "MCP task on {server} finished with status {status}.\n{}",
                output.chars().take(16_000).collect::<String>()
            ),
            tool_calls_count: 0,
            duration_ms: 0,
            timed_out: false,
            child_thread_id: None,
            subagent_failure: None,
            shell_output: None,
        });
        let mut result = result;
        result.task_id = task_id.to_owned();
        result
    }
}
