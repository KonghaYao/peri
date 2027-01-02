//! 共享退役规则：阻断判定、四种关闭原因与停止证明。
//!
//! 一个执行者代次只有两种关闭结局：确认关闭（`Retired`）或保留阻断依据
//! （`StopUnconfirmed`）。任何“看起来空闲”的判定都必须先经过
//! [`AcpSwarmService::retirement_blockers`]；`Idle` 不结算 open turn，`Delete`
//! 只关闭调用方已确认无 turn 的代次，进程退出才做 `host_exited` 结算。
//!
//! 目录负责把条目翻到 `Closing` 并在成功后按代次移除；本模块只做执行者侧的
//! 排空与停止证明，因此同一套规则可以同时服务 Mini 的空闲退役与 Cluster 的
//! `on_sleep`/`on_destroy`。

use std::time::Duration;

use serde_json::{json, Value};

use super::activity::ActivityKind;
use super::session_runtime::BackgroundProbe;
use super::*;
use crate::observability::{StopOutcome, StopReason};

/// 条目关闭的原因；`Idle` 由 Mini 的空闲退役使用，`HostLost` 由 Cluster 的
/// 宿主丢失回调使用。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseReason {
    Idle,
    Delete,
    ProcessExit,
    HostLost,
}

impl CloseReason {
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Delete => "delete",
            Self::ProcessExit => "process_exit",
            Self::HostLost => "host_lost",
        }
    }
}

pub(crate) use self::CloseReason as RetirementReason;

/// 引擎回调确认停止的宽限；Rivet 自己的 sleep grace 另计。
#[cfg_attr(not(feature = "rivet"), allow(dead_code))]
const ENGINE_RETIRE_GRACE: Duration = Duration::from_secs(5);

/// 空闲关闭前向宿主核对后台任务的预算；超时保留最后一份快照。
const BACKGROUND_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// 空闲关闭时的后台探测门槛：未知在重试预算内阻断且不折算成 pending；
/// 达到失败上限后允许最终升级为停止宿主。
enum BackgroundGate {
    Confirmed,
    Unconfirmed,
    Exhausted,
}

/// 退役的全部阻断依据；全零才允许 `Idle` 关闭。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RetirementBlockers {
    /// 条目内仍持有租约的命令数；由目录在同一个条目临界区内补齐。
    pub(crate) commands: usize,
    /// 活动凭证总数（受理提交、turn、审批、停止写入、订阅）。
    pub(crate) activity: usize,
    /// 受管任务（commit/turn/初始化）。
    pub(crate) tasks: usize,
    /// 仍在执行的受理提交（收据候选）。
    pub(crate) inflight_commits: usize,
    /// 运行中的 turn slot。
    pub(crate) running_turn: bool,
    /// 已受理、尚未终态的 turn（含 queued）。
    pub(crate) open_turn: bool,
    /// 仍可答复的审批。
    pub(crate) pending_approvals: usize,
    /// 本会话的活动订阅接收端（含预订阅）。
    pub(crate) subscriptions: usize,
    /// 宿主正在恢复 durable 工作。
    pub(crate) recovering: bool,
    /// 由宿主报告（或最近一次核对）的后台工作数；不是续期凭证。
    pub(crate) pending_background: u32,
    /// 本次无法确认宿主后台工作且仍在有界重试预算内；未知不等于有工作。
    pub(crate) background_unconfirmed: bool,
    /// 仍有下一次触发、等待交付或正在处理的定时任务。
    pub(crate) active_cron: bool,
    /// 本次无法证明定时任务已结束，下次空闲检查重新查询。
    pub(crate) cron_unconfirmed: bool,
    /// 持久行仍为 `running`。
    pub(crate) durable_running: bool,
    /// 持久 turn 仍为 open。
    pub(crate) durable_open_turn: bool,
    /// 专用 Vault 宿主存活；`Idle` 默认不关闭它。
    pub(crate) vault_live: bool,
}

impl RetirementBlockers {
    /// 没有任何持有者：`Idle` 可以封闭入口。
    pub(crate) fn all_clear(&self) -> bool {
        self.commands == 0
            && self.activity == 0
            && self.tasks == 0
            && self.inflight_commits == 0
            && !self.running_turn
            && !self.open_turn
            && self.pending_approvals == 0
            && self.subscriptions == 0
            && !self.recovering
            && self.pending_background == 0
            && !self.background_unconfirmed
            && !self.active_cron
            && !self.cron_unconfirmed
            && !self.durable_running
            && !self.durable_open_turn
            && !self.vault_live
    }

    /// 删除只拒绝 turn 与恢复窗口；订阅、后台任务随会话一起结束。
    pub(crate) fn blocks_delete(&self) -> bool {
        self.running_turn || self.open_turn || self.recovering
    }

    /// 可诊断的阻断快照；不含宿主输出或凭据。
    pub(crate) fn describe(&self) -> Value {
        json!({
            "commands": self.commands,
            "activity": self.activity,
            "tasks": self.tasks,
            "inflightCommits": self.inflight_commits,
            "runningTurn": self.running_turn,
            "openTurn": self.open_turn,
            "pendingApprovals": self.pending_approvals,
            "subscriptions": self.subscriptions,
            "recovering": self.recovering,
            "pendingBackground": self.pending_background,
            "backgroundUnconfirmed": self.background_unconfirmed,
            "activeCron": self.active_cron,
            "cronUnconfirmed": self.cron_unconfirmed,
            "durableRunning": self.durable_running,
            "durableOpenTurn": self.durable_open_turn,
            "vaultLive": self.vault_live,
        })
    }
}

/// 一次关闭请求的结局。
#[derive(Debug)]
pub(crate) enum RetirementOutcome {
    /// 停止证明完整，条目可以按代次移除。
    Retired { reports: Vec<ChildShutdown> },
    /// 仍有持有者；调用方必须保留条目并稍后重试。
    Blocked(RetirementBlockers),
    /// 停止未确认；条目保留，重建必须返回 502 而不是发布第二执行者。
    StopUnconfirmed {
        reports: Vec<ChildShutdown>,
        blockers: RetirementBlockers,
    },
}

/// 停止原因的低基数投影；只用于计数与指标标签。
fn stop_reason(reason: RetirementReason) -> StopReason {
    match reason {
        RetirementReason::Idle => StopReason::Idle,
        RetirementReason::Delete => StopReason::Delete,
        RetirementReason::ProcessExit => StopReason::ProcessExit,
        RetirementReason::HostLost => StopReason::HostLost,
    }
}

/// 停止未确认的公开投影：沿用 502 `upstream_unavailable` + `operation`。
#[must_use]
pub(crate) fn stop_unconfirmed_error(
    logical_id: &LogicalId,
    generation: Option<u64>,
    report: &str,
) -> SwarmError {
    tracing::warn!(
        logical_id = logical_id.as_str(),
        generation,
        report,
        "local stop was not confirmed; the generation stays addressable"
    );
    let mut details = json!({
        "operation": "local_stop_unconfirmed",
        "reason": "stop_unconfirmed",
        "retryable": true,
        "logicalId": logical_id.as_str(),
        "report": report,
    });
    if let Some(generation) = generation {
        details["generation"] = json!(generation);
    }
    SwarmError::upstream_unavailable("local_stop_unconfirmed").with_details(details)
}

/// 删除被执行者拒绝（仍有 turn/恢复窗口）时的可重试错误。
pub(super) fn delete_blocked_error(
    logical_id: &LogicalId,
    blockers: &RetirementBlockers,
) -> SwarmError {
    SwarmError::queue_unavailable("local_generation_closing").with_details(json!({
        "operation": "local_generation_closing",
        "reason": "delete_blocked",
        "retryable": true,
        "logicalId": logical_id.as_str(),
        "blockers": blockers.describe(),
    }))
}

/// 一个 child 的停止是否已确认。
///
/// `already_shutdown` 表示没有宿主句柄可停（从未打开，或已由一次确认关闭取走）；
/// 它是结构性的“无需再停”，与真的排空失败不同。
#[must_use]
fn report_confirmed(report: &ChildShutdown) -> bool {
    report.complete || report.report == "already_shutdown"
}

/// 任一停止报告未确认。
#[must_use]
pub(crate) fn reports_complete(reports: &[ChildShutdown]) -> bool {
    reports.iter().all(report_confirmed)
}

/// 第一个未确认报告的稳定原因；没有报告时用 Vault 专用原因。
#[must_use]
pub(crate) fn first_incomplete_report(reports: &[ChildShutdown]) -> Option<&'static str> {
    reports
        .iter()
        .find(|report| !report_confirmed(report))
        .map(|report| report.report)
}

/// 该错误是否表示“停止未确认”，目录据此保留 `StopUnconfirmed` 条目。
///
/// Vault 的 `vault_runtime_unavailable` 在停止路径上只有未确认一种含义
/// （`stop_unconfirmed()`），因此与 Mini 的 502 一并归类。
#[must_use]
fn is_stop_unconfirmed(error: &SwarmError) -> bool {
    if error.code() == ErrorCode::VaultRuntimeUnavailable {
        return true;
    }
    error.code() == ErrorCode::UpstreamUnavailable
        && error.details().get("operation").and_then(Value::as_str)
            == Some("local_stop_unconfirmed")
}

/// 从错误 details 取出可展示的停止报告。
#[must_use]
fn stop_report_from_error(error: &SwarmError) -> String {
    error
        .details()
        .get("report")
        .and_then(Value::as_str)
        .unwrap_or("stop_unconfirmed")
        .to_owned()
}

/// The scheduler only handles ownership. Translate partial delete outcomes here,
/// where the durable row/host and environment stop contracts are known.
pub(crate) enum DeleteDisposition {
    Removed,
    StopUnconfirmed(String),
    Reopen,
}

impl DeleteDisposition {
    pub(crate) fn from_result(result: &Result<(), SwarmError>) -> Self {
        match result {
            Ok(()) => Self::Removed,
            Err(error) if is_stop_unconfirmed(error) => {
                Self::StopUnconfirmed(stop_report_from_error(error))
            }
            Err(error)
                if error.code() == ErrorCode::SandboxBridgeUnavailable
                    && error.details().get("sandbox_stop").and_then(Value::as_str)
                        == Some("pending") =>
            {
                // Host and row are gone. Only the environment remains retryable.
                Self::Removed
            }
            Err(error)
                if error.details().get("reason").and_then(Value::as_str)
                    == Some("delete_blocked") =>
            {
                // The blocked proof arrived after the row had been removed.
                Self::StopUnconfirmed("delete_blocked".to_owned())
            }
            Err(_) => Self::Reopen,
        }
    }
}

impl AcpSwarmService {
    /// Shutdown may retry a previous incomplete stop while this executor still
    /// holds the child. A missing handle alone cannot prove it stopped.
    pub(crate) fn owns_shutdown_handle(&self) -> bool {
        self.slot.lock().is_some() || self.stopping.lock().is_some()
    }

    /// Collect every holder that must keep this generation alive.
    ///
    /// `durable` adds the two persisted facts an idle expiry needs: a
    /// `running` session row or an open turn row. Delete and process exit skip
    /// the store read because their callers already gated those facts (delete)
    /// or are about to close the store (exit).
    pub(crate) async fn retirement_blockers(
        &self,
        logical_id: &LogicalId,
        durable: bool,
    ) -> Result<RetirementBlockers, SwarmError> {
        let runtime = self.slot_for(logical_id);
        let mut blockers = RetirementBlockers {
            activity: self.activity.total(),
            tasks: self.tasks.active(),
            inflight_commits: self.inflight_commits.lock().len(),
            subscriptions: self.subscription_receiver_count(logical_id.as_str()),
            ..RetirementBlockers::default()
        };
        if let Some(runtime) = &runtime {
            blockers.running_turn = runtime.is_running();
            blockers.open_turn = runtime.log.has_open_turn();
            blockers.pending_approvals = runtime.log.required_actions().len();
            blockers.recovering = runtime.child.recovering();
            blockers.pending_background = runtime.pending_background();
            blockers.vault_live = runtime.has_vault();
        }
        if durable {
            if let Some(row) = self
                .store
                .swarm_get_session(logical_id.as_str())
                .await
                .map_err(|error| store_failure("retirement_session", error))?
            {
                blockers.durable_running = row.state == SessionState::Running;
            }
            blockers.durable_open_turn = self
                .store
                .swarm_has_open_turn(logical_id.as_str())
                .await
                .map_err(|error| store_failure("retirement_open_turn", error))?;
            // Only Mini drives a cron clock. Check it on every otherwise idle
            // generation, even if the prompt reported zero background tasks.
            // slot_for cloned the runtime, so no actor lock spans the RPC.
            if self.config.capability_profile.drive_cron_tick() && blockers.all_clear() {
                if let Some(runtime) = runtime {
                    match runtime.cron_activity(logical_id).await {
                        Some(active) => blockers.active_cron = active,
                        None => blockers.cron_unconfirmed = true,
                    }
                }
            }
        }
        Ok(blockers)
    }

    /// Close one generation for `reason`, with the shared stop proof.
    ///
    /// The caller owns the entry state: `Idle`/`Delete` must already have
    /// flipped it to `Closing`, and `ProcessExit`/`HostLost` bypass the entry
    /// because the whole executor is going away.
    pub(crate) async fn close_generation(
        &self,
        logical_id: &LogicalId,
        reason: RetirementReason,
        grace: Duration,
    ) -> Result<RetirementOutcome, SwarmError> {
        let outcome = match reason {
            RetirementReason::Idle => self.close_idle(logical_id, grace).await?,
            RetirementReason::Delete => self.close_delete(logical_id).await?,
            RetirementReason::ProcessExit | RetirementReason::HostLost => {
                self.close_process_exit(logical_id, grace).await
            }
        };
        // A blocked close attempted no stop; only a real stop proof is counted.
        match &outcome {
            RetirementOutcome::Retired { .. } => self
                .counters
                .stop_recorded(stop_reason(reason), StopOutcome::Confirmed),
            RetirementOutcome::StopUnconfirmed { .. } => self
                .counters
                .stop_recorded(stop_reason(reason), StopOutcome::Unconfirmed),
            RetirementOutcome::Blocked(_) => {}
        }
        Ok(outcome)
    }

    /// Close this generation for an engine idle-sleep callback (`on_sleep`).
    ///
    /// Only a confirmed stop is a clean sleep. The shared idle rule closes a
    /// quiescent generation and deliberately leaves Vault hosts and any holder
    /// to their own paths; once the engine has decided to suspend the actor
    /// those hosts are being lost, so they are closed with the `HostLost`
    /// reason instead of keeping a live child behind.
    #[cfg_attr(not(feature = "rivet"), allow(dead_code))]
    pub(crate) async fn retire_for_engine_sleep(&self) -> Result<(), SwarmError> {
        self.retire_vault_hosts();
        let Some(logical_id) = self.close_target_id() else {
            // The engine callback always owns a key; a standalone executor has
            // no generation left to close.
            return Ok(());
        };
        let outcome = match self
            .close_generation(&logical_id, RetirementReason::Idle, ENGINE_RETIRE_GRACE)
            .await
        {
            Ok(RetirementOutcome::Blocked(blockers)) => {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    blockers = %blockers.describe(),
                    "swarm actor sleep found holders; closing the host as lost"
                );
                self.close_generation(&logical_id, RetirementReason::HostLost, ENGINE_RETIRE_GRACE)
                    .await?
            }
            Ok(outcome) => outcome,
            Err(error) => {
                // The engine is already suspending the actor; an unreadable
                // blocker set must not leave a live child behind. The forced
                // close is logged as a loss, never as a clean idle retirement.
                tracing::error!(
                    logical_id = logical_id.as_str(),
                    error = %error,
                    "swarm actor sleep could not verify idle blockers; closing the host as lost"
                );
                self.close_generation(&logical_id, RetirementReason::HostLost, ENGINE_RETIRE_GRACE)
                    .await?
            }
        };
        match &outcome {
            RetirementOutcome::Retired { reports } => {
                tracing::info!(
                    logical_id = logical_id.as_str(),
                    hosts = reports.len(),
                    "swarm actor sleeping; live hosts shut down"
                );
                Ok(())
            }
            RetirementOutcome::StopUnconfirmed { reports, blockers } => {
                let report = first_incomplete_report(reports).unwrap_or("stop_unconfirmed");
                tracing::error!(
                    logical_id = logical_id.as_str(),
                    report,
                    blockers = %blockers.describe(),
                    "swarm actor sleep left a host whose stop was not confirmed"
                );
                Err(stop_unconfirmed_error(&logical_id, None, report))
            }
            // The forced close above never blocks; keep a failure visible rather
            // than reporting an unclean sleep as success.
            RetirementOutcome::Blocked(blockers) => {
                tracing::error!(
                    logical_id = logical_id.as_str(),
                    blockers = %blockers.describe(),
                    "swarm actor sleep could not close the generation"
                );
                Err(stop_unconfirmed_error(&logical_id, None, "blocked"))
            }
        }
    }

    /// Close this generation for an engine destroy callback (`on_destroy`).
    ///
    /// The callback cannot return an error, so an unconfirmed stop is recorded
    /// with its blockers and kept as `StopUnconfirmed`; it must never be
    /// rewritten as a successful retire.
    #[cfg_attr(not(feature = "rivet"), allow(dead_code))]
    pub(crate) async fn retire_for_engine_destroy(&self) -> RetirementOutcome {
        self.retire_vault_hosts();
        let Some(logical_id) = self.close_target_id() else {
            let reports = self.shutdown_vault_hosts().await;
            return if reports_complete(&reports) {
                RetirementOutcome::Retired { reports }
            } else {
                RetirementOutcome::StopUnconfirmed {
                    reports,
                    blockers: RetirementBlockers::default(),
                }
            };
        };
        match self
            .close_generation(&logical_id, RetirementReason::HostLost, ENGINE_RETIRE_GRACE)
            .await
        {
            Ok(outcome) => {
                match &outcome {
                    RetirementOutcome::Retired { reports } => tracing::info!(
                        logical_id = logical_id.as_str(),
                        hosts = reports.len(),
                        "swarm actor destroyed; live hosts shut down"
                    ),
                    RetirementOutcome::StopUnconfirmed { reports, blockers } => {
                        tracing::error!(
                            logical_id = logical_id.as_str(),
                            report = first_incomplete_report(reports).unwrap_or("stop_unconfirmed"),
                            blockers = %blockers.describe(),
                            "swarm actor destroyed with a host whose stop was not confirmed"
                        );
                    }
                    RetirementOutcome::Blocked(blockers) => tracing::error!(
                        logical_id = logical_id.as_str(),
                        blockers = %blockers.describe(),
                        "swarm actor destroy was unexpectedly blocked"
                    ),
                }
                outcome
            }
            Err(error) => {
                // `HostLost` closes without a fallible store read; if that ever
                // changes, keep the failure visible instead of a clean destroy.
                tracing::error!(
                    logical_id = logical_id.as_str(),
                    error = %error,
                    "swarm actor destroy could not close the generation"
                );
                RetirementOutcome::StopUnconfirmed {
                    reports: Vec::new(),
                    blockers: RetirementBlockers::default(),
                }
            }
        }
    }

    /// Ask the host which background work it still owns before an idle close.
    ///
    /// A previous Turn can finish before a new observer, message or delivery
    /// retry arrives. No live host may be retired on the strength of that snapshot;
    /// the probe result is leased, transient failures back off, and unknown work is
    /// never folded into a synthetic pending count.
    async fn refresh_background_holders(&self, logical_id: &LogicalId) -> BackgroundGate {
        let Some(runtime) = self.slot_for(logical_id) else {
            return BackgroundGate::Confirmed;
        };
        if runtime.pending_background() == 0 && !runtime.child.owns_host().await {
            return BackgroundGate::Confirmed;
        }
        match runtime
            .probe_background(tokio::time::Instant::now(), BACKGROUND_PROBE_TIMEOUT)
            .await
        {
            BackgroundProbe::Confirmed(pending) => {
                tracing::debug!(
                    logical_id = logical_id.as_str(),
                    pending,
                    "host-confirmed background work before an idle close"
                );
                BackgroundGate::Confirmed
            }
            BackgroundProbe::Unconfirmed { attempts } => {
                tracing::debug!(
                    logical_id = logical_id.as_str(),
                    attempts,
                    "host background work unconfirmed; keeping the host without treating it as pending"
                );
                BackgroundGate::Unconfirmed
            }
            BackgroundProbe::Exhausted => {
                tracing::error!(
                    logical_id = logical_id.as_str(),
                    "host background probe exhausted retries; escalating idle retirement"
                );
                BackgroundGate::Exhausted
            }
        }
    }

    /// Idle retirement: no open turn, no background work, no Vault host.
    ///
    /// The Vault runtime is deliberately left running until delete or process
    /// exit (approved P4 default): re-opening a fenced Vault host in the same
    /// process is not proven yet, and an idle turn must never settle a turn.
    async fn close_idle(
        &self,
        logical_id: &LogicalId,
        grace: Duration,
    ) -> Result<RetirementOutcome, SwarmError> {
        // Only the read-only preflight is cancellable. Once a host is taken out
        // of its slot the caller must receive its actual shutdown report.
        let probe = async {
            let gate = self.refresh_background_holders(logical_id).await;
            let mut blockers = self.retirement_blockers(logical_id, true).await?;
            match gate {
                BackgroundGate::Confirmed => {}
                BackgroundGate::Unconfirmed => blockers.background_unconfirmed = true,
                BackgroundGate::Exhausted => {
                    // 连续无法确认宿主后台工作：按最终升级处理，旧快照不再作为永久阻断。
                    tracing::warn!(
                        logical_id = logical_id.as_str(),
                        stale_pending = blockers.pending_background,
                        "escalating idle retirement despite unconfirmed background work"
                    );
                    blockers.pending_background = 0;
                }
            }
            Ok::<_, SwarmError>(blockers)
        };
        let blockers = if grace.is_zero() {
            probe.await?
        } else {
            tokio::time::timeout(grace, probe)
                .await
                .map_err(|_| SwarmError::upstream_unavailable("idle_probe_timeout"))??
        };
        if !blockers.all_clear() {
            return Ok(RetirementOutcome::Blocked(blockers));
        }
        let _activity = self.activity.acquire(ActivityKind::StopWrite);
        let (reports, complete) = self.stop_ordinary_generation(logical_id).await;
        if complete {
            // No receiver can exist (subscriptions are a blocker), but the hub
            // belongs to this generation and must not be inherited.
            self.end_hub(logical_id.as_str(), crate::domain::GapReason::HostGone);
            Ok(RetirementOutcome::Retired { reports })
        } else {
            Ok(RetirementOutcome::StopUnconfirmed { reports, blockers })
        }
    }

    /// Delete retirement: the caller already removed the row and rejected an
    /// open turn; a Vault host keeps its dedicated proof path.
    async fn close_delete(&self, logical_id: &LogicalId) -> Result<RetirementOutcome, SwarmError> {
        let blockers = self.retirement_blockers(logical_id, false).await?;
        if blockers.blocks_delete() {
            return Ok(RetirementOutcome::Blocked(blockers));
        }
        if blockers.vault_live {
            // A dedicated host is never stopped by the ordinary path; the
            // delete caller must use `close_vault_session` first.
            return Ok(RetirementOutcome::StopUnconfirmed {
                reports: Vec::new(),
                blockers,
            });
        }
        let _activity = self.activity.acquire(ActivityKind::StopWrite);
        let (reports, complete) = self.stop_ordinary_generation(logical_id).await;
        if complete {
            Ok(RetirementOutcome::Retired { reports })
        } else {
            Ok(RetirementOutcome::StopUnconfirmed { reports, blockers })
        }
    }

    /// Stop the ordinary host (never a Vault one) and report completeness.
    async fn stop_ordinary_generation(&self, logical_id: &LogicalId) -> (Vec<ChildShutdown>, bool) {
        let Some(report) = self.stop_runtime(logical_id).await else {
            return (Vec::new(), true);
        };
        let complete = report_confirmed(&report);
        (vec![report], complete)
    }

    /// Process/actor exit: force every host down and settle what is left.
    ///
    /// The order is the #730 contract: close each child, wait (bounded by the
    /// caller's absolute deadline) for the turn tasks to write their own
    /// terminal, retry a retained terminal, then settle anything still open as
    /// `host_exited`. Mini closes the store right after this call.
    async fn close_process_exit(
        &self,
        logical_id: &LogicalId,
        grace: Duration,
    ) -> RetirementOutcome {
        let blockers = self
            .retirement_blockers(logical_id, false)
            .await
            .unwrap_or_default();
        let _activity = self.activity.acquire(ActivityKind::StopWrite);
        let deadline = tokio::time::Instant::now() + grace;
        let mut reports = self.shutdown_vault_hosts().await;
        let runtimes = self.take_ordinary_runtimes().await;
        for runtime in &runtimes {
            if let Err(error) = runtime
                .log
                .invalidate_approvals(crate::domain::SettlementReason::ActorLost)
                .await
            {
                tracing::warn!(
                    logical_id = %runtime.log.logical_id(),
                    error = %error,
                    "swarm approval invalidation on shutdown was not persisted"
                );
            }
            // 进程要退出：旧代次的迟到通知不得写进即将关闭的 store。
            runtime.log.retire();
        }
        for runtime in &runtimes {
            let report = runtime.child.shutdown().await;
            if !report_confirmed(&report) {
                *self.stopping.lock() = Some(Arc::clone(runtime));
            }
            reports.push(report);
        }
        // Let the prompt tasks observe the closed transport and write their own
        // terminal; a timed-out turn is settled below instead of being lost.
        for runtime in &runtimes {
            let mut slot = runtime.gate.subscribe();
            if tokio::time::timeout_at(deadline, slot.wait_for(Option::is_none))
                .await
                .is_err()
            {
                tracing::warn!(
                    logical_id = %runtime.log.logical_id(),
                    "swarm turn did not close within the shutdown grace; settling it"
                );
            }
        }
        for runtime in &runtimes {
            let logical_id = runtime.log.logical_id();
            // A turn that already finished but could not write its terminal is
            // owed a real outcome. Persist it before the synthetic settlement
            // below, which would otherwise overwrite `completed` with
            // `host_exited` (#732).
            {
                let _terminal = runtime.log.lock_terminal().await;
                if let Err(error) = runtime.log.retry_pending_terminal_locked().await {
                    tracing::warn!(
                        logical_id,
                        error = %error,
                        "swarm shutdown could not write the retained turn terminal"
                    );
                }
            }
            match self.store.swarm_get_session(logical_id).await {
                Ok(Some(row)) => {
                    if let Err(error) = crate::service::settle_ownerless_turns(
                        self.store.as_ref(),
                        &row,
                        crate::service::TurnSettlement::HostExited,
                        false,
                    )
                    .await
                    {
                        tracing::warn!(
                            logical_id,
                            error = %error,
                            "swarm shutdown could not settle the interrupted turn"
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    logical_id,
                    error = %error,
                    "swarm shutdown could not read the session for settlement"
                ),
            }
        }
        // The executor may still be held by observers after it leaves the
        // directory. Explicitly close every stream, including pre-subscriptions.
        self.end_hub(logical_id.as_str(), crate::domain::GapReason::HostGone);
        if reports_complete(&reports) {
            RetirementOutcome::Retired { reports }
        } else {
            RetirementOutcome::StopUnconfirmed { reports, blockers }
        }
    }
}

impl SessionRuntime {
    // Both idle retirement and token renewal must preserve a Mini host if
    // its cron state is active or cannot be confirmed.
    pub(super) async fn cron_activity(&self, logical_id: &LogicalId) -> Option<bool> {
        match peri_time::timeout(BACKGROUND_PROBE_TIMEOUT, self.child.has_active_cron()).await {
            Ok(Ok(active)) => Some(active),
            Ok(Err(_)) | Err(_) => {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    "could not confirm cron inactivity; keeping the host"
                );
                None
            }
        }
    }
}
