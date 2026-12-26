use super::retention;
use super::Arc;
use super::AtomicBool;
use super::BufReader;
use super::BufferBudget;
use super::CancellationToken;
use super::Child;
use super::ChildStderr;
use super::ChildStdout;
use super::Duration;
use super::Error;
use super::EventAdmission;
use super::EventBuffer;
use super::EventPage;
use super::HashMap;
use super::Instant;
use super::MonitorEvent;
use super::Mutex;
use super::Ordering;
use super::Path;
use super::PathBuf;
use super::ProcessTree;
use super::Regex;
use super::Serialize;
use super::INSTANCE_EVENT_BYTES;
use super::MAX_READ_BYTES;
use super::MAX_READ_EVENTS;
use super::MAX_TASK_BYTES;
use super::MAX_TASK_EVENTS;
use super::MIN_TASK_BYTES;
use std::fmt;
use std::fmt::{Debug, Formatter};

/// Default task lifetime: one hour.
pub const DEFAULT_DEADLINE_MS: u64 = 60 * 60 * 1000;

/// Maximum task lifetime: 24 hours. Requests above this are rejected.
pub const MAX_DEADLINE_MS: u64 = 24 * 60 * 60 * 1000;

/// Default ring buffer capacity.
pub const DEFAULT_MAX_EVENTS: usize = 2_000;

/// Default ring buffer byte budget.
pub const DEFAULT_MAX_BYTES: usize = 1024 * 1024;

/// Default number of events returned by one read.
pub const DEFAULT_READ_LIMIT: usize = 200;

/// Default byte budget for one read.
pub const DEFAULT_READ_BYTES: usize = 64 * 1024;

/// Retained task records per instance. Terminal tasks are pruned first.
pub const MAX_RETAINED_TASKS: usize = 128;

/// Terminal records and their remaining events expire five minutes after exit.
pub const TERMINAL_RETENTION: Duration = Duration::from_secs(5 * 60);

pub(super) const RETENTION_SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// Maximum characters accepted for the `alert` regex.
pub const MAX_ALERT_PATTERN_CHARS: usize = 512;

/// Maximum bytes accepted for the optional `label`.
pub const MAX_LABEL_BYTES: usize = 256;

/// Maximum bytes accepted for a stop `reason`.
pub const MAX_REASON_BYTES: usize = 256;

/// Public task status. Internal cancellation cleanup projects as `working`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorStatus {
    Working,
    Completed,
    Failed,
    Cancelled,
}

impl MonitorStatus {
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TaskState {
    Working,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
}

impl TaskState {
    pub(super) fn public(self) -> MonitorStatus {
        match self {
            Self::Working | Self::Cancelling => MonitorStatus::Working,
            Self::Completed => MonitorStatus::Completed,
            Self::Failed => MonitorStatus::Failed,
            Self::Cancelled => MonitorStatus::Cancelled,
        }
    }
}

/// Cleanup facts reported by `monitor_stop`. Cancellation acknowledgement and
/// process cleanup are separate signals. Wire keys are camelCase
/// (`requested`, `processTerminated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReport {
    /// A stop or MCP cancellation was requested for this task.
    pub requested: bool,
    /// The owned process tree is confirmed gone.
    pub process_terminated: bool,
}

/// Read-only task projection used by `monitor_read`, `monitor_list`,
/// `monitor_stop`, and `tasks/get`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSnapshot {
    pub task_id: String,
    pub label: Option<String>,
    pub status: MonitorStatus,
    pub status_message: Option<String>,
    pub started_at: String,
    pub last_updated_at: String,
    pub deadline_at: String,
    pub finished_at: Option<String>,
    pub event_count: usize,
    pub dropped: u64,
    pub alert_matched: u64,
    pub last_alert_seq: Option<u64>,
    pub cleanup: CleanupReport,
}

/// Start receipt returned before the first `monitor_read`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedMonitor {
    pub task_id: String,
    pub status: &'static str,
    pub started_at: String,
    pub deadline_at: String,
    pub label: Option<String>,
}

/// `monitor_read` response. Wire keys are camelCase (`nextSeq`,
/// `truncated`, `dropped`).
///
/// A terminal task remains readable until its record expires or is pruned.
/// Task and instance budgets may evict old events earlier and report `dropped`.
/// Keep reading while `truncated` is true even if `status` is already terminal.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadResult {
    pub events: Vec<MonitorEvent>,
    pub next_seq: u64,
    pub status: MonitorStatus,
    /// The page stopped at a read bound (event count or byte budget); more
    /// events may remain. This is not the per-event "line cut at 16 KiB" flag.
    pub truncated: bool,
    pub dropped: u64,
}

/// `monitor_start` request after JSON parsing.
#[derive(Debug, Clone, Default)]
pub struct StartRequest {
    pub command: String,
    pub cwd: Option<String>,
    pub label: Option<String>,
    pub alert: Option<String>,
    pub deadline_ms: Option<u64>,
    pub max_events: Option<usize>,
    pub max_bytes: Option<usize>,
}

/// Validated start input.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedStart {
    pub command: String,
    pub cwd: String,
    pub label: Option<String>,
    pub alert: Option<Regex>,
    pub deadline: Duration,
    pub max_events: usize,
    pub max_bytes: usize,
}

/// Monitor domain error. Text appears in the model-facing failure projection,
/// so it never includes captured output or credentials.
#[derive(Debug, Error)]
pub enum MonitorError {
    #[error("command must not be empty")]
    EmptyCommand,
    #[error("deadline_ms must be between 1 and {MAX_DEADLINE_MS}")]
    InvalidDeadline,
    #[error("max_events must be between 1 and {MAX_TASK_EVENTS}")]
    InvalidMaxEvents,
    #[error("max_bytes must be between {MIN_TASK_BYTES} and {MAX_TASK_BYTES}")]
    InvalidMaxBytes,
    #[error("limit must be between 1 and {max}")]
    InvalidLimit { max: usize },
    #[error("invalid alert pattern: {0}")]
    InvalidAlert(String),
    #[error("{field} exceeds {max} bytes")]
    TooLong { field: &'static str, max: usize },
    #[error("max_bytes must be between 1 and {max}")]
    InvalidReadBytes { max: usize },
    #[error("unknown task")]
    UnknownTask,
    #[error("{0}")]
    InvalidParameter(String),
    #[error("monitor task capacity reached; stop an existing task before starting another")]
    CapacityReached,
    #[error("failed to prepare monitor process tree: {0}")]
    ProcessTree(#[source] std::io::Error),
    #[error("failed to start monitor command: {0}")]
    Spawn(#[source] std::io::Error),
}

pub(super) struct TaskInner {
    pub(super) state: TaskState,
    pub(super) status_message: Option<String>,
    pub(super) last_updated_at: String,
    pub(super) finished_at: Option<String>,
    pub(super) finished_at_monotonic: Option<Instant>,
    pub(super) terminal: bool,
    pub(super) cleanup: CleanupReport,
}

/// Cumulative alert projection updated together with the latest match sequence,
/// so a `tasks/get` snapshot cannot observe the count without its sequence.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct AlertCounters {
    pub(super) matched: u64,
    pub(super) last_seq: Option<u64>,
}

pub(super) struct MonitorTask {
    pub(super) id: String,
    pub(super) owner: Option<String>,
    pub(super) label: Option<String>,
    pub(super) alert: Option<Regex>,
    pub(super) started_at: String,
    pub(super) started_at_monotonic: Instant,
    pub(super) deadline_at: String,
    pub(super) deadline: Duration,
    pub(super) inner: Mutex<TaskInner>,
    pub(super) buffer: Arc<Mutex<EventBuffer>>,
    pub(super) buffers: Arc<BufferBudget>,
    pub(super) alerts: Mutex<AlertCounters>,
    pub(super) cancel: CancellationToken,
}

impl EventAdmission for MonitorTask {
    fn admit(&self, event: crate::buffer::CapturedEvent) {
        self.admit_event(event);
    }
}

impl MonitorTask {
    /// Admit one captured line into the ring buffer and update the cumulative
    /// alert projection when it matches.
    pub(crate) fn admit_event(&self, event: crate::buffer::CapturedEvent) {
        let matched = self
            .alert
            .as_ref()
            .is_some_and(|alert| alert.is_match(&event.text));
        let Some(seq) = self.buffers.push(&self.id, event) else {
            return;
        };
        if !matched {
            return;
        }
        let mut alerts = self.alerts.lock();
        alerts.matched = alerts.matched.saturating_add(1);
        alerts.last_seq = Some(seq);
    }

    pub(super) fn visible_to(&self, owner: Option<&str>) -> bool {
        match (self.owner.as_deref(), owner) {
            (Some(task_owner), Some(caller)) => task_owner == caller,
            _ => true,
        }
    }

    pub(super) fn is_terminal(&self) -> bool {
        self.inner.lock().terminal
    }

    pub(super) fn status(&self) -> MonitorStatus {
        self.inner.lock().state.public()
    }

    pub(super) fn request_stop(&self, reason: &str) -> bool {
        let mut inner = self.inner.lock();
        // Only the first stop owns the reason and timestamp. A host tasks/cancel
        // can arrive while monitor_stop is still waiting for process cleanup.
        if inner.state != TaskState::Working {
            return false;
        }
        inner.cleanup.requested = true;
        inner.state = TaskState::Cancelling;
        inner.status_message = Some(reason.to_string());
        inner.last_updated_at = peri_time::now_utc_rfc3339();
        drop(inner);
        self.cancel.cancel();
        true
    }

    pub(super) fn finalize(
        &self,
        status: MonitorStatus,
        message: String,
        process_terminated: bool,
    ) {
        let terminal_state = match status {
            MonitorStatus::Completed => TaskState::Completed,
            MonitorStatus::Failed => TaskState::Failed,
            // A non-terminal projection cannot commit a terminal record.
            MonitorStatus::Working | MonitorStatus::Cancelled => TaskState::Cancelled,
        };
        let mut inner = self.inner.lock();
        if inner.terminal {
            return;
        }
        // Preserve the stop reason recorded by `request_stop`; cancellation
        // acknowledgement must not erase why the task ended.
        let message = if terminal_state == TaskState::Cancelled {
            inner
                .status_message
                .clone()
                .filter(|message| !message.is_empty())
                .unwrap_or(message)
        } else {
            message
        };
        let now = peri_time::now_utc_rfc3339();
        inner.state = terminal_state;
        inner.status_message = Some(message);
        inner.last_updated_at = now.clone();
        inner.finished_at = Some(now);
        inner.finished_at_monotonic = Some(Instant::now());
        inner.cleanup.process_terminated = process_terminated;
        inner.terminal = true;
    }

    pub(super) fn snapshot(&self) -> TaskSnapshot {
        let (
            status,
            status_message,
            started_at,
            last_updated_at,
            deadline_at,
            finished_at,
            cleanup,
        ) = {
            let inner = self.inner.lock();
            (
                inner.state.public(),
                inner.status_message.clone(),
                self.started_at.clone(),
                inner.last_updated_at.clone(),
                self.deadline_at.clone(),
                inner.finished_at.clone(),
                inner.cleanup,
            )
        };
        let (event_count, dropped) = {
            let buffer = self.buffer.lock();
            (buffer.len(), buffer.dropped())
        };
        let alerts = *self.alerts.lock();
        TaskSnapshot {
            task_id: self.id.clone(),
            label: self.label.clone(),
            status,
            status_message,
            started_at,
            last_updated_at,
            deadline_at,
            finished_at,
            event_count,
            dropped,
            alert_matched: alerts.matched,
            last_alert_seq: alerts.last_seq,
            cleanup,
        }
    }
}

/// Instance-scoped monitor state. One state is shared by all connections to the
/// same builtin instance; tasks are filtered by session owner on access.
pub struct MonitorState {
    pub(super) cwd: String,
    pub(super) tasks: Arc<Mutex<HashMap<String, Arc<MonitorTask>>>>,
    pub(super) buffers: Arc<BufferBudget>,
    pub(super) maintenance_started: AtomicBool,
    pub(super) maintenance_cancel: CancellationToken,
    pub(super) retention: Duration,
    pub(super) sweep_interval: Duration,
}

impl Debug for MonitorState {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MonitorState")
            .field("cwd", &self.cwd)
            .field("maintenance_started", &self.maintenance_started)
            .field("retention", &self.retention)
            .field("sweep_interval", &self.sweep_interval)
            .finish_non_exhaustive()
    }
}

impl MonitorState {
    #[must_use]
    pub fn new(cwd: impl Into<String>) -> Self {
        Self {
            cwd: cwd.into(),
            tasks: Arc::new(Mutex::new(HashMap::new())),
            buffers: Arc::new(BufferBudget::new(INSTANCE_EVENT_BYTES)),
            maintenance_started: AtomicBool::new(false),
            maintenance_cancel: CancellationToken::new(),
            retention: TERMINAL_RETENTION,
            sweep_interval: RETENTION_SWEEP_INTERVAL,
        }
    }

    /// Start one command-backed monitor task and return its receipt.
    pub async fn start(
        &self,
        request: StartRequest,
        owner: Option<String>,
    ) -> Result<StartedMonitor, MonitorError> {
        self.start_pinned(request, owner, None).await
    }

    pub(crate) async fn start_pinned(
        &self,
        request: StartRequest,
        owner: Option<String>,
        lease: Option<peri_acp_types::workspace_execution::WorkspaceLease>,
    ) -> Result<StartedMonitor, MonitorError> {
        let resolved = resolve_start(&request, &self.cwd)?;
        let remote = peri_mcp_common::workspace::remote(&lease).cloned();

        // Keep capacity admission and insertion in one synchronous lock scope;
        // simultaneous starts must not each reserve the last free slot.
        let mut tasks = self.tasks.lock();
        if tasks.len() >= MAX_RETAINED_TASKS {
            prune_terminal(&mut tasks, &self.buffers);
            if tasks.len() >= MAX_RETAINED_TASKS {
                return Err(MonitorError::CapacityReached);
            }
        }

        let task_id = format!("monitor-{}", uuid::Uuid::now_v7());
        let started_at_monotonic = Instant::now();
        let started_at = peri_time::now_utc_rfc3339();
        let deadline_at = peri_time::format_utc_rfc3339(peri_time::now_wall() + resolved.deadline);

        let local = if remote.is_none() {
            let mut command = peri_mcp_common::shell::shell_command(&resolved.command, &[]);
            command
                .current_dir(&resolved.cwd)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut tree = ProcessTree::try_new().map_err(MonitorError::ProcessTree)?;
            tree.prepare(&mut command);
            let mut child = command.spawn().map_err(MonitorError::Spawn)?;
            if let Err(error) = tree.attach(&child) {
                tree.terminate();
                let _ = child.start_kill();
                return Err(MonitorError::ProcessTree(error));
            }
            let stdout = child
                .stdout
                .take()
                .expect("piped monitor stdout is present after spawn");
            let stderr = child
                .stderr
                .take()
                .expect("piped monitor stderr is present after spawn");

            Some((child, tree, stdout, stderr))
        } else {
            None
        };
        let task = Arc::new(MonitorTask {
            id: task_id.clone(),
            owner,
            label: resolved.label.clone(),
            alert: resolved.alert.clone(),
            started_at: started_at.clone(),
            started_at_monotonic,
            deadline_at: deadline_at.clone(),
            deadline: resolved.deadline,
            inner: Mutex::new(TaskInner {
                state: TaskState::Working,
                status_message: Some(
                    "Monitor command started; read incremental events with monitor_read.".into(),
                ),
                last_updated_at: started_at.clone(),
                finished_at: None,
                finished_at_monotonic: None,
                terminal: false,
                cleanup: CleanupReport {
                    requested: false,
                    process_terminated: false,
                },
            }),
            buffer: Arc::new(Mutex::new(EventBuffer::new(
                resolved.max_events,
                resolved.max_bytes,
            ))),
            buffers: Arc::clone(&self.buffers),
            alerts: Mutex::new(AlertCounters::default()),
            cancel: CancellationToken::new(),
        });

        self.buffers
            .register(task_id.clone(), Arc::clone(&task.buffer));
        tasks.insert(task_id.clone(), Arc::clone(&task));
        drop(tasks);
        self.start_maintenance();
        tokio::spawn(async move {
            if let Some(view) = remote {
                super::remote::run(task, view, resolved.command, request.cwd).await;
            } else if let Some((child, tree, stdout, stderr)) = local {
                run_task(task, child, tree, stdout, stderr).await;
            }
            drop(lease);
        });

        Ok(StartedMonitor {
            task_id,
            status: MonitorStatus::Working.as_str(),
            started_at,
            deadline_at,
            label: resolved.label,
        })
    }

    /// Fetch one page after an exclusive sequence cursor.
    pub fn read(
        &self,
        task_id: &str,
        owner: Option<&str>,
        after_seq: Option<u64>,
        limit: usize,
        max_bytes: usize,
    ) -> Result<ReadResult, MonitorError> {
        let task = self.task(task_id, owner)?;
        let (limit, max_bytes) = validate_read_limits(limit, max_bytes)?;
        let EventPage {
            events,
            next_seq,
            truncated,
            dropped,
        } = task.buffer.lock().read(after_seq, limit, max_bytes);
        Ok(ReadResult {
            events,
            next_seq,
            status: task.status(),
            truncated,
            dropped,
        })
    }

    /// Request stop and wait up to three seconds for process cleanup.
    pub async fn stop(
        &self,
        task_id: &str,
        owner: Option<&str>,
        reason: Option<String>,
    ) -> Result<TaskSnapshot, MonitorError> {
        let task = self.task(task_id, owner)?;
        let reason = reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .unwrap_or("Stop requested.")
            .to_string();
        if reason.len() > MAX_REASON_BYTES {
            return Err(MonitorError::TooLong {
                field: "reason",
                max: MAX_REASON_BYTES,
            });
        }
        task.request_stop(&reason);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !task.is_terminal() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(task.snapshot())
    }

    /// MCP `tasks/cancel`: acknowledge immediately; cleanup is observed later
    /// through `tasks/get`.
    pub fn request_cancel(
        &self,
        task_id: &str,
        owner: Option<&str>,
        reason: &str,
    ) -> Result<(), MonitorError> {
        let task = self.task(task_id, owner)?;
        task.request_stop(reason);
        Ok(())
    }

    /// `tasks/get` projection.
    pub fn snapshot(
        &self,
        task_id: &str,
        owner: Option<&str>,
    ) -> Result<TaskSnapshot, MonitorError> {
        Ok(self.task(task_id, owner)?.snapshot())
    }

    /// MCP TTL is measured from creation, while terminal retention begins at
    /// completion. Publish the matching finite lifetime on each observation.
    pub(crate) fn task_ttl_ms(&self, task_id: &str) -> Result<u64, MonitorError> {
        let task = self.task(task_id, None)?;
        let finished = task.inner.lock().finished_at_monotonic;
        let lifetime = finished.map_or(task.deadline, |finished| {
            finished.saturating_duration_since(task.started_at_monotonic)
        });
        Ok(u64::try_from(lifetime.saturating_add(self.retention).as_millis()).unwrap_or(u64::MAX))
    }

    /// Session-scoped summaries, newest first, without event bodies.
    #[must_use]
    pub fn list(
        &self,
        owner: Option<&str>,
        include_ended: bool,
        limit: usize,
    ) -> Vec<TaskSnapshot> {
        let tasks = self.tasks.lock();
        let mut snapshots: Vec<TaskSnapshot> = tasks
            .values()
            .filter(|task| task.visible_to(owner))
            .map(|task| task.snapshot())
            .filter(|snapshot| include_ended || !snapshot.status.is_terminal())
            .collect();
        snapshots.sort_by(|left, right| right.started_at.cmp(&left.started_at));
        snapshots.truncate(limit);
        snapshots
    }

    pub(super) fn task(
        &self,
        task_id: &str,
        owner: Option<&str>,
    ) -> Result<Arc<MonitorTask>, MonitorError> {
        let tasks = self.tasks.lock();
        let task = tasks.get(task_id).ok_or(MonitorError::UnknownTask)?;
        if !task.visible_to(owner) {
            return Err(MonitorError::UnknownTask);
        }
        Ok(Arc::clone(task))
    }

    pub(super) fn start_maintenance(&self) {
        if !self.maintenance_started.swap(true, Ordering::AcqRel) {
            retention::spawn(
                Arc::downgrade(&self.tasks),
                Arc::downgrade(&self.buffers),
                self.maintenance_cancel.clone(),
                self.retention,
                self.sweep_interval,
            );
        }
    }
}

impl Drop for MonitorState {
    fn drop(&mut self) {
        self.maintenance_cancel.cancel();
        // Instance replacement / process shutdown: request cancellation for
        // every live command. The runner owns process-tree cleanup; this drop
        // only stops new work from outliving the instance's registry.
        for task in self.tasks.lock().values() {
            task.cancel.cancel();
        }
    }
}

/// Validate start input and resolve the effective cwd and limits.
pub(crate) fn resolve_start(
    request: &StartRequest,
    default_cwd: &str,
) -> Result<ResolvedStart, MonitorError> {
    let command = request.command.trim();
    if command.is_empty() {
        return Err(MonitorError::EmptyCommand);
    }
    let deadline_ms = request.deadline_ms.unwrap_or(DEFAULT_DEADLINE_MS);
    if deadline_ms == 0 || deadline_ms > MAX_DEADLINE_MS {
        return Err(MonitorError::InvalidDeadline);
    }
    let max_events = request.max_events.unwrap_or(DEFAULT_MAX_EVENTS);
    if max_events == 0 || max_events > MAX_TASK_EVENTS {
        return Err(MonitorError::InvalidMaxEvents);
    }
    let max_bytes = request.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
    if !(MIN_TASK_BYTES..=MAX_TASK_BYTES).contains(&max_bytes) {
        return Err(MonitorError::InvalidMaxBytes);
    }
    let cwd = resolve_cwd(request.cwd.as_deref(), default_cwd);
    let label = request
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_string);
    if label
        .as_ref()
        .is_some_and(|label| label.len() > MAX_LABEL_BYTES)
    {
        return Err(MonitorError::TooLong {
            field: "label",
            max: MAX_LABEL_BYTES,
        });
    }
    let alert = resolve_alert(request.alert.as_deref())?;
    Ok(ResolvedStart {
        command: command.to_string(),
        cwd,
        label,
        alert,
        deadline: Duration::from_millis(deadline_ms),
        max_events,
        max_bytes,
    })
}

/// Compile the alert pattern with the linear-time `regex` engine.
///
/// Invalid or oversized patterns are rejected before any process starts.
pub(super) fn resolve_alert(alert: Option<&str>) -> Result<Option<Regex>, MonitorError> {
    let Some(pattern) = alert.map(str::trim).filter(|pattern| !pattern.is_empty()) else {
        return Ok(None);
    };
    if pattern.chars().count() > MAX_ALERT_PATTERN_CHARS {
        return Err(MonitorError::InvalidAlert(format!(
            "pattern exceeds {MAX_ALERT_PATTERN_CHARS} characters"
        )));
    }
    Regex::new(pattern)
        .map(Some)
        .map_err(|error| MonitorError::InvalidAlert(error.to_string()))
}

pub(super) fn resolve_cwd(requested: Option<&str>, default_cwd: &str) -> String {
    let Some(requested) = requested.map(str::trim).filter(|cwd| !cwd.is_empty()) else {
        return default_cwd.to_string();
    };
    let path = Path::new(requested);
    if path.is_absolute() {
        requested.to_string()
    } else {
        PathBuf::from(default_cwd)
            .join(path)
            .to_string_lossy()
            .into_owned()
    }
}

pub(super) fn prune_terminal(
    tasks: &mut HashMap<String, Arc<MonitorTask>>,
    buffers: &BufferBudget,
) {
    let terminal: Vec<String> = tasks
        .values()
        .filter(|task| task.is_terminal())
        .map(|task| task.id.clone())
        .collect();
    for task_id in terminal {
        buffers.remove(&task_id);
        tasks.remove(&task_id);
    }
}

pub(super) async fn run_task(
    task: Arc<MonitorTask>,
    mut child: Child,
    tree: ProcessTree,
    stdout: ChildStdout,
    stderr: ChildStderr,
) {
    let mut out = tokio::spawn(super::capture_lines(
        BufReader::new(stdout),
        "stdout",
        Arc::clone(&task),
    ));
    let mut err = tokio::spawn(super::capture_lines(
        BufReader::new(stderr),
        "stderr",
        Arc::clone(&task),
    ));

    let deadline = tokio::time::sleep(task.deadline);
    tokio::pin!(deadline);
    let mut cancelled = false;
    let mut timed_out = false;

    let exit = tokio::select! {
        biased;
        _ = task.cancel.cancelled() => {
            cancelled = true;
            tree.terminate();
            let _ = child.start_kill();
            child.wait().await
        }
        _ = &mut deadline => {
            timed_out = true;
            tree.terminate();
            let _ = child.start_kill();
            child.wait().await
        }
        result = child.wait() => result,
    };

    if task.cancel.is_cancelled() {
        cancelled = true;
    }

    // Descendants may outlive the direct shell. Bound the wait, then stop the
    // capture workers so they cannot append events after terminal commit.
    let _ = tokio::time::timeout(Duration::from_secs(2), tree.wait_for_exit()).await;
    let process_terminated = tree.is_stopped();
    let drain = async {
        let _ = (&mut out).await;
        let _ = (&mut err).await;
    };
    if tokio::time::timeout(Duration::from_secs(1), drain)
        .await
        .is_err()
    {
        out.abort();
        err.abort();
    }

    let (status, message) = if cancelled {
        (
            MonitorStatus::Cancelled,
            "Monitor stopped before the command exited.".to_string(),
        )
    } else if timed_out {
        (
            MonitorStatus::Failed,
            "Monitor deadline exceeded; command terminated.".to_string(),
        )
    } else {
        match exit {
            Ok(exit) if exit.success() => (
                MonitorStatus::Completed,
                "Command exited successfully.".to_string(),
            ),
            Ok(exit) => (
                MonitorStatus::Failed,
                match exit.code() {
                    Some(code) => format!("Command exited with status {code}."),
                    None => "Command terminated by a signal.".to_string(),
                },
            ),
            Err(error) => (
                MonitorStatus::Failed,
                format!("Failed to wait for command exit: {error}"),
            ),
        }
    };
    task.finalize(status, message, process_terminated);
}

/// Parse-level constants exposed for request validation tests.
pub(crate) fn validate_read_limits(
    limit: usize,
    max_bytes: usize,
) -> Result<(usize, usize), MonitorError> {
    if limit == 0 || limit > MAX_READ_EVENTS {
        return Err(MonitorError::InvalidLimit {
            max: MAX_READ_EVENTS,
        });
    }
    if max_bytes == 0 || max_bytes > MAX_READ_BYTES {
        return Err(MonitorError::InvalidReadBytes {
            max: MAX_READ_BYTES,
        });
    }
    Ok((limit, max_bytes))
}
