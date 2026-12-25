//! Service snapshot 的周期协调器。
//!
//! 这个协调器只负责按既有节奏采样源、调用各责任单元并把观察结果交给统一
//! 提交门；它不在渲染期产生副作用。文件、memory、会话列表、会话元数据和会话
//! 服务各自维护 last-good/节流状态；提交门负责一次身份重验和类型明确的部分发布。
//! 本批只拆职责，仍串行完成单次 tick，不引入独立调度或新增查询；慢任务不会
//! 叠加相同 key 的刷新，但仍会等待本 tick 其它观察值。

use super::commit;
use super::file_scan;
use super::memory_scan;
use super::session_metadata;
use super::session_services;
use super::thread_list_refresh;

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use peri_acp_types::permission::SharedPermissionMode;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::acp_client::AcpTuiClient;
use crate::app::service_registry::{ProcessResourceMonitor, SharedPeriConfig};

use commit::ProcessSnapshotPatch;
use commit::ProjectionAtoms;
use commit::ProjectionIdentity;
use commit::ServiceSnapshotPatch;
use commit::SessionSnapshotPatch;
use commit::SnapshotPatch;
use file_scan::FileScan;
use memory_scan::MemoryScan;
use session_metadata::SessionMetadata;
use session_metadata::SessionMetadataRefresh;

use session_services::SessionServices;
use thread_list_refresh::ThreadListRefresh;

// 操作后的主动刷新使先前开始的周期采样失效，避免迟到旧结果覆盖新状态。
pub(super) static MCP_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn mcp_revision() -> u64 {
    MCP_REVISION.load(std::sync::atomic::Ordering::Acquire)
}

/// Cron 查询起始序号：每次 `cron/list` 查询（周期与重读）开始时领取一个更大的值。
///
/// 它只回答「这次查询比哪些查询更晚发起」，与响应到达顺序无关。领取不发布、也不
/// 淘汰任何在途结果；只有通过发布门的结果才会推进下面的已发布序号。
pub(super) static CRON_QUERY_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// 最后一次通过发布门的查询起始序号。
///
/// 发布门只接受「起始序号 > 本值」的结果，接受后把本值更新为该起始序号。于是早发起
/// 的结果无论先到后到都不能淘汰晚发起的结果，晚发起的结果即使先到也照常发布。
/// 会话边界把它推进到当前查询序号，使所有在途查询失效。
pub(super) static CRON_PUBLISHED_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// 领取一次查询的起始序号；调用发生在请求发出之前。
pub(super) fn claim_cron_query_seq() -> u64 {
    CRON_QUERY_SEQ.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}

pub(super) fn cron_published_seq() -> u64 {
    CRON_PUBLISHED_SEQ.load(std::sync::atomic::Ordering::Acquire)
}

/// 接受一次发布：把最后已发布序号更新为该查询的起始序号。
///
/// 调用方必须已持有发布锁并通过「起始序号 > 最后的已发布序号」的判定；本函数只
/// 单调推进，不重读、不失效自己。
pub(super) fn accept_cron_query_seq(seq: u64) {
    CRON_PUBLISHED_SEQ.store(seq, std::sync::atomic::Ordering::Release);
}

/// 使所有在途查询失效：把最后已发布序号推进到当前查询序号。调用方须持有发布锁。
///
/// 在途查询的起始序号都 ≤ 推进后的值，返回时一律被发布门拒绝；之后领取的查询
/// 序号更大，不受影响。
pub(super) fn invalidate_cron_queries() {
    let latest = CRON_QUERY_SEQ.load(std::sync::atomic::Ordering::Acquire);
    CRON_PUBLISHED_SEQ.store(latest, std::sync::atomic::Ordering::Release);
}

/// 快照源——从 `ServiceRegistry` 抽出的可跨 task 共享句柄。
#[derive(Clone)]
pub struct SnapshotSource {
    pub cwd: String,
    pub client: Option<AcpTuiClient>,
    pub peri_config: SharedPeriConfig,
    pub permission_mode: Arc<SharedPermissionMode>,
    pub resource_monitor: Arc<Mutex<ProcessResourceMonitor>>,
    pub hooks: Vec<crate::kit::atoms::HookSummary>,
    pub plugins: Vec<crate::kit::atoms::PluginSummary>,
    pub providers: Vec<crate::kit::atoms::ProviderSummary>,
}

/// 启动 service snapshot 后台任务：每 2 秒轮询，并响应执行目录发布通知。
pub fn spawn_service_snapshot(
    src: SnapshotSource,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_service_snapshot(
        src,
        shutdown,
        SlowSnapshotRefresh::default(),
    ))
}

pub(super) async fn run_service_snapshot(
    src: SnapshotSource,
    shutdown: CancellationToken,
    mut slow: SlowSnapshotRefresh,
) {
    let mut execution_cwd = src
        .client
        .as_ref()
        .map(AcpTuiClient::subscribe_execution_cwd);
    let mut interval = peri_time::interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(peri_time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                debug!("service_snapshot: shutdown signal received, exiting");
                break;
            }
            Ok(()) = async {
                match execution_cwd.as_mut() {
                    Some(changes) => changes.changed().await,
                    None => std::future::pending().await,
                }
            } => {}
            _ = interval.tick() => {}
        }
        if let Some(changes) = execution_cwd.as_mut() {
            changes.borrow_and_update();
        }
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            result = tick_once(&src, &mut slow) => {
                if let Err(error) = result {
                    warn!(%error, "service_snapshot: tick failed");
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct SlowSnapshotRefresh {
    pub(super) services_identity: Option<(String, u64)>,
    pub(super) services: SessionServices,
    pub(super) files: FileScan,
    pub(super) file_epoch: Option<u64>,
    pub(super) threads: ThreadListRefresh,
    pub(super) memory: MemoryScan,
    pub(super) metadata: SessionMetadataRefresh,
}

impl SlowSnapshotRefresh {
    pub(super) fn reset_services(&mut self, identity: Option<&(String, u64)>) {
        if identity != self.services_identity.as_ref() {
            self.services = SessionServices::default();
            self.services_identity = identity.cloned();
        }
    }
}

/// 执行一次采样。每个责任单元完成自己的刷新后，只通过 `commit_projection` 发布。
pub(super) async fn tick_once(
    src: &SnapshotSource,
    slow: &mut SlowSnapshotRefresh,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (memory_mb, cpu_percent) = {
        let mut monitor = src.resource_monitor.lock();
        monitor.refresh_if_needed();
        (monitor.memory_mb(), monitor.cpu_percent())
    };
    let base_metadata = SessionMetadata::from_config(&src.peri_config, src.permission_mode.load());
    let now = peri_time::monotonic_now();
    // 重置代次与 cwd 一同在首个 await 之前采样：本次 tick 的整批观察值都归这一个代次，
    // 期间发生的会话边界会让提交门拒绝整批。
    let bridge_reset = BRIDGE_RESET_COUNTER.get();
    let mcp_revision = mcp_revision();
    let active_cwd = ACTIVE_EXECUTION_CWD.state().read().clone();
    let cwd = active_cwd.clone().unwrap_or_else(|| src.cwd.clone());
    let scope = THREAD_BROWSER_SCOPE.get();
    let archived = THREAD_BROWSER_ARCHIVED.get();
    let mut thread_error = THREAD_LIST_ERROR.state().read().clone();
    let mut has_more = THREAD_LIST_HAS_MORE.get();
    let page_count = THREAD_LIST_PAGE_COUNT.get();

    let thread_observation = slow
        .threads
        .refresh(now, src.client.as_ref(), &cwd, scope, archived, page_count)
        .await;
    if thread_observation.refreshed {
        thread_error = thread_observation.error;
        has_more = thread_observation.has_more;
    }
    // Local ownership does not imply local execution. This shallow scanner
    // has no remote counterpart. Do not expose local files as remote matches.
    let file_epoch = crate::kit::workspace_switch::with_local_epoch(|epoch| epoch);
    if slow.file_epoch != file_epoch {
        slow.files = FileScan::default();
        slow.file_epoch = file_epoch;
    }
    if file_epoch.is_some() {
        slow.files.refresh(now, &cwd).await;
    }
    slow.memory.refresh(now).await;

    let session_id = ACTIVE_SESSION_ID.state().read().clone();
    let identity = src
        .client
        .as_ref()
        .and_then(AcpTuiClient::stable_session_identity);
    slow.reset_services(identity.as_ref());
    // 本批的 Cron 查询就从这里开始：先领取起始序号，本 tick 的整批 Cron 观察都归
    // 这一个序号。更早开始的查询即使晚返回也不能淘汰它，反之亦然。
    let cron_query_seq = claim_cron_query_seq();
    let services = slow
        .services
        .refresh(src, &session_id, identity.as_ref(), bridge_reset)
        .await;

    let metadata = slow
        .metadata
        .refresh(src.client.as_ref(), &session_id, base_metadata)
        .await;
    // 周期采样失败时采用同作用域最近一次成功发布值，避免回退到更旧的缓存。
    if slow.services.cron.phase != crate::kit::atoms::CronProjectionPhase::Ready {
        let published = CRON_PROJECTION.state().read().clone();
        let published_jobs = CRON_JOBS.state().read().clone();
        session_services::merge_published_cron(
            &mut slow.services.cron,
            &published,
            &published_jobs,
            &session_id,
            bridge_reset,
        );
    }
    let cron_jobs = slow.services.cron.jobs.clone();
    let cron_projection = crate::kit::atoms::CronProjection {
        phase: slow.services.cron.phase,
        error: slow.services.cron.error.clone(),
        // 来源作用域取本批观察的身份：提交门保证它与当前会话实例一致。
        session_id: session_id.clone(),
        bridge_reset,
    };
    let services_patch = ServiceSnapshotPatch {
        mcp: slow.services.mcp.clone(),
        cron_total: cron_jobs.len(),
        cron_enabled: cron_jobs.iter().filter(|job| job.enabled).count(),
    };

    let expected = ProjectionIdentity {
        active_cwd,
        session_id,
        session_generation: identity,
        scope,
        archived,
        page_count,
        bridge_reset,
        mcp_revision,
        cron_query_seq,
    };
    let patches = [
        SnapshotPatch::Cwd(cwd),
        SnapshotPatch::Process(ProcessSnapshotPatch {
            memory_mb,
            cpu_percent,
        }),
        SnapshotPatch::Session(SessionSnapshotPatch {
            provider_name: metadata.provider_name,
            model_alias: metadata.model_alias,
            model_name: metadata.model_name,
            effort: metadata.effort,
            permission_mode: metadata.permission_mode,
        }),
        SnapshotPatch::Services(services_patch),
    ];
    let committed = commit::commit_projection(
        src.client.as_ref(),
        &expected,
        &patches,
        ProjectionAtoms {
            title: metadata.title,
            projection_error: services.error,
            plugin_error: services.plugin_error,
            mcp_error: services.mcp_error,
            thread_error,
            has_more,
            threads: thread_observation.entries,
            cron_jobs,
            cron: cron_projection,
            files: slow.files.entries.clone(),
            file_epoch,
            hooks: services.hooks,
            plugins: services.plugins,
            providers: session_metadata::derive_providers(&src.peri_config),
            mcp_servers: slow.services.mcp_servers.clone(),
            memory_entries: slow.memory.entries.clone(),
        },
    );
    if !committed {
        return Ok(());
    }
    Ok(())
}

use crate::kit::atoms::ACTIVE_EXECUTION_CWD;

use crate::kit::atoms::CRON_JOBS;

use crate::kit::atoms::CRON_PROJECTION;

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::THREAD_BROWSER_ARCHIVED;

use crate::kit::atoms::THREAD_BROWSER_SCOPE;

use crate::kit::atoms::THREAD_LIST_ERROR;

use crate::kit::atoms::THREAD_LIST_HAS_MORE;

use crate::kit::atoms::THREAD_LIST_PAGE_COUNT;
